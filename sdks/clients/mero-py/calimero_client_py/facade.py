"""The operations of core's node API, one method each: generated, do not edit.

Made by scripts/generate_facade.py from core's docs/public/openapi.json and the
generated calls in `calimero_client_py.openapi`. Reach them on a client:
`client.orgs.invite_create(org=..., role="member")`. Arguments are
keyword-only: the path's, the query's and the JSON body's fields; a
raw-byte body is `body=`. Each returns the generated model of the success
answer and raises `CloudError` on a refusal. A `412 CONFIRM_REQUIRED` is
answered with the client's passkey (`Client.use_passkey`) and a `428
OPERATOR_SIGNATURE_REQUIRED` with its operator key
or signer (`Client.use_operator_key`, `Client.use_operator_signer`); per
call, `confirm=` takes a passkey, a ready `confirm` value or `False`, and
`operator_proof=` an operator seed (hex), a signer, a ready
`operatorProof` value or `False`. `client.json.<group>` answers JSON.
"""

from .openapi.api.accounts import account_apps as _account_apps
from .openapi.api.accounts import account_proof_prove as _account_proof_prove
from .openapi.api.accounts import account_recovery_begin as _account_recovery_begin
from .openapi.api.accounts import account_recovery_cancel as _account_recovery_cancel
from .openapi.api.accounts import account_recovery_finish as _account_recovery_finish
from .openapi.api.accounts import account_recovery_start as _account_recovery_start
from .openapi.api.accounts import activity_list as _activity_list
from .openapi.api.accounts import alias_delete as _alias_delete
from .openapi.api.accounts import alias_get as _alias_get
from .openapi.api.accounts import alias_list as _alias_list
from .openapi.api.accounts import alias_set as _alias_set
from .openapi.api.accounts import apikey_create as _apikey_create
from .openapi.api.accounts import apikey_list as _apikey_list
from .openapi.api.accounts import apikey_revoke as _apikey_revoke
from .openapi.api.accounts import change_cancel as _change_cancel
from .openapi.api.accounts import change_finish as _change_finish
from .openapi.api.accounts import joint_accept as _joint_accept
from .openapi.api.accounts import joint_approve as _joint_approve
from .openapi.api.accounts import joint_create as _joint_create
from .openapi.api.accounts import joint_list as _joint_list
from .openapi.api.accounts import joint_withdraw as _joint_withdraw
from .openapi.api.accounts import login_begin as _login_begin
from .openapi.api.accounts import login_finish as _login_finish
from .openapi.api.accounts import logout as _logout
from .openapi.api.accounts import logout_all as _logout_all
from .openapi.api.accounts import me as _me
from .openapi.api.accounts import passkey_add_begin as _passkey_add_begin
from .openapi.api.accounts import passkey_add_finish as _passkey_add_finish
from .openapi.api.accounts import passkey_label as _passkey_label
from .openapi.api.accounts import passkey_remove as _passkey_remove
from .openapi.api.accounts import recovery_create as _recovery_create
from .openapi.api.accounts import recovery_remove as _recovery_remove
from .openapi.api.accounts import refresh as _refresh
from .openapi.api.accounts import register_begin as _register_begin
from .openapi.api.accounts import register_finish as _register_finish
from .openapi.api.accounts import session_revoke as _session_revoke
from .openapi.api.accounts import sessions_list as _sessions_list
from .openapi.api.accounts import usage as _usage
from .openapi.api.apps import app_abi as _app_abi
from .openapi.api.apps import app_access as _app_access
from .openapi.api.apps import app_approve_upgrade as _app_approve_upgrade
from .openapi.api.apps import app_attestation as _app_attestation
from .openapi.api.apps import app_create as _app_create
from .openapi.api.apps import app_delegate as _app_delegate
from .openapi.api.apps import app_delegations as _app_delegations
from .openapi.api.apps import app_delete as _app_delete
from .openapi.api.apps import app_egress as _app_egress
from .openapi.api.apps import app_get as _app_get
from .openapi.api.apps import app_invite_create as _app_invite_create
from .openapi.api.apps import app_invite_list as _app_invite_list
from .openapi.api.apps import app_invite_revoke as _app_invite_revoke
from .openapi.api.apps import app_link as _app_link
from .openapi.api.apps import app_links as _app_links
from .openapi.api.apps import app_list as _app_list
from .openapi.api.apps import app_metadata as _app_metadata
from .openapi.api.apps import app_method as _app_method
from .openapi.api.apps import app_move as _app_move
from .openapi.api.apps import app_openapi as _app_openapi
from .openapi.api.apps import app_origin_add as _app_origin_add
from .openapi.api.apps import app_origin_remove as _app_origin_remove
from .openapi.api.apps import app_origins as _app_origins
from .openapi.api.apps import app_outbound_log as _app_outbound_log
from .openapi.api.apps import app_policy as _app_policy
from .openapi.api.apps import app_policy_set as _app_policy_set
from .openapi.api.apps import app_run as _app_run
from .openapi.api.apps import app_runs as _app_runs
from .openapi.api.apps import app_secret_clear as _app_secret_clear
from .openapi.api.apps import app_secret_set as _app_secret_set
from .openapi.api.apps import app_secrets as _app_secrets
from .openapi.api.apps import app_set_egress as _app_set_egress
from .openapi.api.apps import app_storage as _app_storage
from .openapi.api.apps import app_transfer as _app_transfer
from .openapi.api.apps import app_undelegate as _app_undelegate
from .openapi.api.apps import app_undo as _app_undo
from .openapi.api.apps import app_undo_view as _app_undo_view
from .openapi.api.apps import app_unlink as _app_unlink
from .openapi.api.apps import app_update as _app_update
from .openapi.api.apps import app_upgrade as _app_upgrade
from .openapi.api.apps import app_upgrade_unit as _app_upgrade_unit
from .openapi.api.apps import app_usage as _app_usage
from .openapi.api.apps import app_xcalls as _app_xcalls
from .openapi.api.apps import bytes_egress_log as _bytes_egress_log
from .openapi.api.apps import bytes_egress_read as _bytes_egress_read
from .openapi.api.apps import bytes_egress_set as _bytes_egress_set
from .openapi.api.apps import embed_sites_get as _embed_sites_get
from .openapi.api.apps import embed_sites_set as _embed_sites_set
from .openapi.api.apps import export_app as _export_app
from .openapi.api.apps import export_log as _export_log
from .openapi.api.apps import export_ref as _export_ref
from .openapi.api.apps import intents as _intents
from .openapi.api.apps import job_receipt_receipt as _job_receipt_receipt
from .openapi.api.apps import jobs_cancel as _jobs_cancel
from .openapi.api.apps import presence_get as _presence_get
from .openapi.api.apps import presence_publish as _presence_publish
from .openapi.api.apps import public_link_bodies as _public_link_bodies
from .openapi.api.apps import public_link_create as _public_link_create
from .openapi.api.apps import public_link_list as _public_link_list
from .openapi.api.apps import public_link_revoke as _public_link_revoke
from .openapi.api.apps import public_view_read as _public_view_read
from .openapi.api.apps import views as _views
from .openapi.api.apps import watch_add as _watch_add
from .openapi.api.apps import watch_remove as _watch_remove
from .openapi.api.consent import consent_page_create as _consent_page_create
from .openapi.api.consent import consent_page_result as _consent_page_result
from .openapi.api.ops import ops_app_names_get as _ops_app_names_get
from .openapi.api.ops import ops_app_names_set as _ops_app_names_set
from .openapi.api.ops import ops_apps as _ops_apps
from .openapi.api.ops import ops_backup as _ops_backup
from .openapi.api.ops import ops_backup_key as _ops_backup_key
from .openapi.api.ops import ops_build as _ops_build
from .openapi.api.ops import ops_build_status as _ops_build_status
from .openapi.api.ops import ops_cluster as _ops_cluster
from .openapi.api.ops import ops_cluster_owner as _ops_cluster_owner
from .openapi.api.ops import ops_deployer_grant as _ops_deployer_grant
from .openapi.api.ops import ops_deployer_revoke_delete as _ops_deployer_revoke_delete
from .openapi.api.ops import ops_deployer_revoke_post as _ops_deployer_revoke_post
from .openapi.api.ops import ops_deployment as _ops_deployment
from .openapi.api.ops import ops_deployments_granted as _ops_deployments_granted
from .openapi.api.ops import ops_differences as _ops_differences
from .openapi.api.ops import ops_digest_difference as _ops_digest_difference
from .openapi.api.ops import ops_drain_node as _ops_drain_node
from .openapi.api.ops import ops_groups as _ops_groups
from .openapi.api.ops import ops_instance_cap_get as _ops_instance_cap_get
from .openapi.api.ops import ops_instance_cap_set as _ops_instance_cap_set
from .openapi.api.ops import ops_job_node_attestation as _ops_job_node_attestation
from .openapi.api.ops import ops_joint_accounts_get as _ops_joint_accounts_get
from .openapi.api.ops import ops_joint_accounts_set as _ops_joint_accounts_set
from .openapi.api.ops import ops_managed_package_set as _ops_managed_package_set
from .openapi.api.ops import ops_managed_packages as _ops_managed_packages
from .openapi.api.ops import ops_metrics as _ops_metrics
from .openapi.api.ops import ops_org_upgrade as _ops_org_upgrade
from .openapi.api.ops import ops_org_upgrade_status as _ops_org_upgrade_status
from .openapi.api.ops import ops_orgs as _ops_orgs
from .openapi.api.ops import ops_outbound as _ops_outbound
from .openapi.api.ops import ops_package_get as _ops_package_get
from .openapi.api.ops import ops_package_install as _ops_package_install
from .openapi.api.ops import ops_package_list as _ops_package_list
from .openapi.api.ops import ops_package_uninstall as _ops_package_uninstall
from .openapi.api.ops import ops_package_upload as _ops_package_upload
from .openapi.api.ops import (
    ops_package_version_uninstall as _ops_package_version_uninstall,
)
from .openapi.api.ops import ops_placement as _ops_placement
from .openapi.api.ops import ops_pools_get as _ops_pools_get
from .openapi.api.ops import ops_pools_set as _ops_pools_set
from .openapi.api.ops import ops_prices_get as _ops_prices_get
from .openapi.api.ops import ops_prices_set as _ops_prices_set
from .openapi.api.ops import ops_quotas_get as _ops_quotas_get
from .openapi.api.ops import ops_quotas_set as _ops_quotas_set
from .openapi.api.ops import ops_receipt_key as _ops_receipt_key
from .openapi.api.ops import ops_recover as _ops_recover
from .openapi.api.ops import ops_recovery_files as _ops_recovery_files
from .openapi.api.ops import ops_register_node as _ops_register_node
from .openapi.api.ops import ops_release as _ops_release
from .openapi.api.ops import ops_release_deadline as _ops_release_deadline
from .openapi.api.ops import ops_release_deadline_lift as _ops_release_deadline_lift
from .openapi.api.ops import ops_remove_node as _ops_remove_node
from .openapi.api.ops import ops_restore as _ops_restore
from .openapi.api.ops import ops_secret as _ops_secret
from .openapi.api.ops import ops_secret_clear as _ops_secret_clear
from .openapi.api.ops import ops_secret_grant as _ops_secret_grant
from .openapi.api.ops import ops_secret_grants as _ops_secret_grants
from .openapi.api.ops import ops_secret_revoke as _ops_secret_revoke
from .openapi.api.ops import ops_secret_set as _ops_secret_set
from .openapi.api.ops import ops_secret_usage as _ops_secret_usage
from .openapi.api.ops import ops_secrets as _ops_secrets
from .openapi.api.ops import ops_served as _ops_served
from .openapi.api.ops import ops_set_backup_key as _ops_set_backup_key
from .openapi.api.ops import ops_set_replicas as _ops_set_replicas
from .openapi.api.ops import ops_sign_up_invite_create as _ops_sign_up_invite_create
from .openapi.api.ops import ops_sign_up_invite_list as _ops_sign_up_invite_list
from .openapi.api.ops import (
    ops_sign_up_invite_revoke_delete as _ops_sign_up_invite_revoke_delete,
)
from .openapi.api.ops import (
    ops_sign_up_invite_revoke_post as _ops_sign_up_invite_revoke_post,
)
from .openapi.api.ops import ops_sign_up_set as _ops_sign_up_set
from .openapi.api.ops import ops_status as _ops_status
from .openapi.api.ops import ops_upgrade as _ops_upgrade
from .openapi.api.organizations import app_team_list as _app_team_list
from .openapi.api.organizations import app_teams_scope as _app_teams_scope
from .openapi.api.organizations import invite_create as _invite_create
from .openapi.api.organizations import invite_list as _invite_list
from .openapi.api.organizations import invite_redeem as _invite_redeem
from .openapi.api.organizations import invite_revoke as _invite_revoke
from .openapi.api.organizations import member_metadata as _member_metadata
from .openapi.api.organizations import member_remove_teams as _member_remove_teams
from .openapi.api.organizations import member_set_teams as _member_set_teams
from .openapi.api.organizations import org_all_apps as _org_all_apps
from .openapi.api.organizations import org_apps as _org_apps
from .openapi.api.organizations import org_backup_key as _org_backup_key
from .openapi.api.organizations import org_capabilities as _org_capabilities
from .openapi.api.organizations import org_create as _org_create
from .openapi.api.organizations import org_delete as _org_delete
from .openapi.api.organizations import org_egress as _org_egress
from .openapi.api.organizations import org_get as _org_get
from .openapi.api.organizations import org_members as _org_members
from .openapi.api.organizations import org_metadata as _org_metadata
from .openapi.api.organizations import org_outbound_approval as _org_outbound_approval
from .openapi.api.organizations import org_policy as _org_policy
from .openapi.api.organizations import org_policy_set as _org_policy_set
from .openapi.api.organizations import org_publisher as _org_publisher
from .openapi.api.organizations import org_release_approval as _org_release_approval
from .openapi.api.organizations import org_remove_member as _org_remove_member
from .openapi.api.organizations import org_rename as _org_rename
from .openapi.api.organizations import org_set_backup_key as _org_set_backup_key
from .openapi.api.organizations import org_set_member as _org_set_member
from .openapi.api.organizations import org_settings as _org_settings
from .openapi.api.organizations import org_updates as _org_updates
from .openapi.api.organizations import org_upgrade as _org_upgrade
from .openapi.api.organizations import org_upgrade_retry as _org_upgrade_retry
from .openapi.api.organizations import org_upgrade_status as _org_upgrade_status
from .openapi.api.organizations import org_usage as _org_usage
from .openapi.api.organizations import publisher_upgrade as _publisher_upgrade
from .openapi.api.organizations import recovery_cancel as _recovery_cancel
from .openapi.api.organizations import recovery_finish as _recovery_finish
from .openapi.api.organizations import recovery_set as _recovery_set
from .openapi.api.organizations import recovery_start as _recovery_start
from .openapi.api.organizations import team_create as _team_create
from .openapi.api.organizations import team_delete as _team_delete
from .openapi.api.organizations import team_get as _team_get
from .openapi.api.organizations import team_remove_member as _team_remove_member
from .openapi.api.organizations import team_set_member as _team_set_member
from .openapi.api.organizations import team_update as _team_update
from .openapi.api.packages import bundle_put as _bundle_put
from .openapi.api.packages import origins_add as _origins_add
from .openapi.api.packages import origins_list as _origins_list
from .openapi.api.packages import origins_remove as _origins_remove
from .openapi.api.packages import package_capabilities as _package_capabilities
from .openapi.api.packages import package_frontend as _package_frontend
from .openapi.api.packages import package_get as _package_get
from .openapi.api.packages import package_handover as _package_handover
from .openapi.api.packages import package_handover_state as _package_handover_state
from .openapi.api.packages import package_install as _package_install
from .openapi.api.packages import package_list as _package_list
from .openapi.api.packages import package_recipes as _package_recipes
from .openapi.api.packages import package_uninstall as _package_uninstall
from .openapi.api.packages import package_upload as _package_upload
from .openapi.api.packages import (
    package_version_uninstall as _package_version_uninstall,
)
from .openapi.api.public import attestation as _attestation
from .openapi.api.public import health as _health
from .openapi.api.public import publisher_binding as _publisher_binding
from .openapi.api.public import releases_public as _releases_public
from .openapi.api.public import restore_recover_holder as _restore_recover_holder
from .openapi.api.sign_up_and_deployments import (
    account_page_create as _account_page_create,
)
from .openapi.api.sign_up_and_deployments import (
    account_page_open_app as _account_page_open_app,
)
from .openapi.api.sign_up_and_deployments import deployer_grant as _deployer_grant
from .openapi.api.sign_up_and_deployments import deployer_list as _deployer_list
from .openapi.api.sign_up_and_deployments import deployer_revoke as _deployer_revoke
from .openapi.api.sign_up_and_deployments import deployment_create as _deployment_create
from .openapi.api.sign_up_and_deployments import deployment_delete as _deployment_delete
from .openapi.api.sign_up_and_deployments import (
    deployment_gate_set as _deployment_gate_set,
)
from .openapi.api.sign_up_and_deployments import deployment_get as _deployment_get
from .openapi.api.sign_up_and_deployments import deployment_list as _deployment_list
from .openapi.api.sign_up_and_deployments import deployment_offer as _deployment_offer
from .openapi.api.sign_up_and_deployments import deployment_orgs as _deployment_orgs
from .openapi.api.sign_up_and_deployments import (
    deployment_secret_clear as _deployment_secret_clear,
)
from .openapi.api.sign_up_and_deployments import (
    deployment_secret_set as _deployment_secret_set,
)
from .openapi.api.sign_up_and_deployments import (
    deployment_secrets as _deployment_secrets,
)
from .openapi.api.sign_up_and_deployments import (
    deployment_sign_up_setting_set as _deployment_sign_up_setting_set,
)
from .openapi.api.sign_up_and_deployments import (
    deployment_transfer_accept as _deployment_transfer_accept,
)
from .openapi.api.sign_up_and_deployments import (
    deployment_transfer_cancel as _deployment_transfer_cancel,
)
from .openapi.api.sign_up_and_deployments import (
    deployment_transfer_offer as _deployment_transfer_offer,
)
from .openapi.api.sign_up_and_deployments import (
    deployment_withdraw as _deployment_withdraw,
)
from .openapi.api.sign_up_and_deployments import (
    sign_up_invite_create as _sign_up_invite_create,
)
from .openapi.api.sign_up_and_deployments import (
    sign_up_invite_list as _sign_up_invite_list,
)
from .openapi.api.sign_up_and_deployments import (
    sign_up_invite_revoke as _sign_up_invite_revoke,
)
from .openapi.api.sign_up_and_deployments import sign_up_public as _sign_up_public
from .openapi.api.sign_up_and_deployments import sign_up_set as _sign_up_set
from .openapi.models import AccountPageCreateBody
from .openapi.models import AccountPageOpenAppBody
from .openapi.models import AccountProofProveBody
from .openapi.models import AccountRecoveryBeginBody
from .openapi.models import AccountRecoveryFinishBody
from .openapi.models import AccountRecoveryStartBody
from .openapi.models import AliasSetBody
from .openapi.models import AllAppsBody
from .openapi.models import ApikeyCreateBody
from .openapi.models import AppAccessBody
from .openapi.models import AppApproveUpgradeBody
from .openapi.models import AppCreateBody
from .openapi.models import AppDelegateBody
from .openapi.models import AppExport
from .openapi.models import AppInviteCreateBody
from .openapi.models import AppLinkBody
from .openapi.models import AppMethodJsonBody
from .openapi.models import AppMoveBody
from .openapi.models import AppOriginAddBody
from .openapi.models import AppOriginRemoveBody
from .openapi.models import AppSecretSetBody
from .openapi.models import AppSetEgressBody
from .openapi.models import AppTransferBody
from .openapi.models import AppUndoBody
from .openapi.models import AppUnlinkBody
from .openapi.models import AppUpgradeBody
from .openapi.models import AppUpgradeUnitBody
from .openapi.models import AttestationForm
from .openapi.models import AttestationPurpose
from .openapi.models import BackupKeyBody
from .openapi.models import BytesEgressSetBody
from .openapi.models import CapabilitiesBody
from .openapi.models import ChangeCancelBody
from .openapi.models import ChangeFinishBody
from .openapi.models import ConfirmOnly
from .openapi.models import ConsentPageCreateBodyType0
from .openapi.models import ConsentPageCreateBodyType1
from .openapi.models import ConsentPageCreateBodyType10
from .openapi.models import ConsentPageCreateBodyType11
from .openapi.models import ConsentPageCreateBodyType12
from .openapi.models import ConsentPageCreateBodyType13
from .openapi.models import ConsentPageCreateBodyType14
from .openapi.models import ConsentPageCreateBodyType15
from .openapi.models import ConsentPageCreateBodyType16
from .openapi.models import ConsentPageCreateBodyType17
from .openapi.models import ConsentPageCreateBodyType18
from .openapi.models import ConsentPageCreateBodyType19
from .openapi.models import ConsentPageCreateBodyType2
from .openapi.models import ConsentPageCreateBodyType20
from .openapi.models import ConsentPageCreateBodyType21
from .openapi.models import ConsentPageCreateBodyType22
from .openapi.models import ConsentPageCreateBodyType23
from .openapi.models import ConsentPageCreateBodyType24
from .openapi.models import ConsentPageCreateBodyType25
from .openapi.models import ConsentPageCreateBodyType3
from .openapi.models import ConsentPageCreateBodyType4
from .openapi.models import ConsentPageCreateBodyType5
from .openapi.models import ConsentPageCreateBodyType6
from .openapi.models import ConsentPageCreateBodyType7
from .openapi.models import ConsentPageCreateBodyType8
from .openapi.models import ConsentPageCreateBodyType9
from .openapi.models import DeployerBody
from .openapi.models import DeploymentBody
from .openapi.models import DeploymentGateBody
from .openapi.models import DeploymentSecretBody
from .openapi.models import DeploymentSignUpBody
from .openapi.models import DeploymentTransferAcceptBody
from .openapi.models import DeploymentTransferOfferBody
from .openapi.models import EmbedSitesSetBody
from .openapi.models import HandoverBody
from .openapi.models import IntentsBody
from .openapi.models import InviteBody
from .openapi.models import JointApproveBody
from .openapi.models import JointCreateBody
from .openapi.models import JointWithdrawBody
from .openapi.models import LoginBeginBody
from .openapi.models import LoginFinishBody
from .openapi.models import MemberBody
from .openapi.models import MetadataBody
from .openapi.models import OfferBody
from .openapi.models import OperatorSecretChange
from .openapi.models import OpsAppNamesSetBody
from .openapi.models import OpsBuildBody
from .openapi.models import OpsClusterOwnerBody
from .openapi.models import OpsDigestDifferenceBody
from .openapi.models import OpsInstanceCapSetBody
from .openapi.models import OpsJointAccountsSetBody
from .openapi.models import OpsManagedPackageSetBody
from .openapi.models import OpsOutboundBody
from .openapi.models import OpsPackageInstallBody
from .openapi.models import OpsPoolsSetBody
from .openapi.models import OpsPricesSetBody
from .openapi.models import OpsRecoverBody
from .openapi.models import OpsRegisterNodeBody
from .openapi.models import OpsReleaseBody
from .openapi.models import OpsReleaseDeadlineBody
from .openapi.models import OpsRestoreBody
from .openapi.models import OpsSecretSetBody
from .openapi.models import OpsSetBackupKeyBody
from .openapi.models import OpsSetReplicasBody
from .openapi.models import OpsSignUpInviteCreateBody
from .openapi.models import OpsSignUpSetBody
from .openapi.models import OpsUpgradeBody
from .openapi.models import OrgBody
from .openapi.models import OrgEgressBody
from .openapi.models import OrgMembersDetail
from .openapi.models import OrgOutboundApprovalBody
from .openapi.models import OrgReleaseApprovalBody
from .openapi.models import OrgSettingsBody
from .openapi.models import OrgUpgradeBody
from .openapi.models import OrgUpgradeRetryBody
from .openapi.models import OriginsAddBody
from .openapi.models import OriginsRemoveBody
from .openapi.models import PackageInstallBody
from .openapi.models import PasskeyAddFinishBody
from .openapi.models import PasskeyLabelBody
from .openapi.models import PresencePublishBody
from .openapi.models import ProofOnly
from .openapi.models import PublicLinkBodiesBody
from .openapi.models import PublicLinkCreateBody
from .openapi.models import PublisherBody
from .openapi.models import PublisherUpgradeBody
from .openapi.models import QuotaChanges
from .openapi.models import RecoveryKeyBody
from .openapi.models import RecoveryStartBody
from .openapi.models import RefreshBody
from .openapi.models import RegisterBeginBody
from .openapi.models import RegisterFinishBody
from .openapi.models import RenameOrgBody
from .openapi.models import RestoreRecoverHolderBody
from .openapi.models import ScopeAppsBody
from .openapi.models import SignUpInviteCreateBody
from .openapi.models import SignUpSetBody
from .openapi.models import TeamBody
from .openapi.models import TeamDeleteBody
from .openapi.models import TeamIdsBody
from .openapi.models import TeamMemberBody
from .openapi.models import TeamRowsBody
from .openapi.models import TeamUpdateBody
from .openapi.models import UpgradePolicyBody
from .openapi.models import ViewsBody
from .openapi.models import WatchAddBody
from ._facade import UNSET, Group, Operation

_APP_ABI = Operation(
    _app_abi,
    "app_abi",
    body="none",
    answer="json",
)
_APP_ACCESS = Operation(
    _app_access,
    "app_access",
    body=AppAccessBody,
    answer="json",
)
_APP_APPROVE_UPGRADE = Operation(
    _app_approve_upgrade,
    "app_approve_upgrade",
    body=AppApproveUpgradeBody,
    answer="json",
    confirm=True,
)
_APP_ATTESTATION = Operation(
    _app_attestation,
    "app_attestation",
    body="none",
    answer="json",
)
_BYTES_EGRESS_LOG = Operation(
    _bytes_egress_log,
    "bytes_egress_log",
    body="none",
    answer="json",
)
_BYTES_EGRESS_READ = Operation(
    _bytes_egress_read,
    "bytes_egress_read",
    body="none",
    answer="json",
)
_BYTES_EGRESS_SET = Operation(
    _bytes_egress_set,
    "bytes_egress_set",
    body=BytesEgressSetBody,
    answer="json",
    confirm=True,
)
_INTENTS = Operation(
    _intents,
    "intents",
    body=IntentsBody,
    answer="json",
    confirm=True,
    retry_requires="idempotencyKey",
)
_APP_CREATE = Operation(
    _app_create,
    "app_create",
    body=AppCreateBody,
    answer="json",
)
_APP_DELEGATE = Operation(
    _app_delegate, "app_delegate", body=AppDelegateBody, answer="json", confirm=True
)
_APP_DELEGATIONS = Operation(
    _app_delegations,
    "app_delegations",
    body="none",
    answer="json",
)
_APP_DELETE = Operation(
    _app_delete,
    "app_delete",
    body="none",
    answer="json",
)
_APP_EGRESS = Operation(
    _app_egress,
    "app_egress",
    body="none",
    answer="json",
)
_EMBED_SITES_GET = Operation(
    _embed_sites_get,
    "embed_sites_get",
    body="none",
    answer="json",
)
_EMBED_SITES_SET = Operation(
    _embed_sites_set,
    "embed_sites_set",
    body=EmbedSitesSetBody,
    answer="json",
    confirm=True,
)
_EXPORT_APP = Operation(
    _export_app, "export_app", body=AppExport, answer="bytes", confirm=True
)
_EXPORT_LOG = Operation(
    _export_log,
    "export_log",
    body="none",
    answer="json",
)
_EXPORT_REF = Operation(
    _export_ref, "export_ref", body=AppExport, answer="bytes", confirm=True
)
_APP_GET = Operation(
    _app_get,
    "app_get",
    body="none",
    answer="json",
)
_APP_INVITE_CREATE = Operation(
    _app_invite_create,
    "app_invite_create",
    body=AppInviteCreateBody,
    answer="json",
    confirm=True,
)
_APP_INVITE_LIST = Operation(
    _app_invite_list,
    "app_invite_list",
    body="none",
    answer="json",
)
_APP_INVITE_REVOKE = Operation(
    _app_invite_revoke,
    "app_invite_revoke",
    body=ConfirmOnly,
    answer="json",
    confirm=True,
)
_JOB_RECEIPT_RECEIPT = Operation(
    _job_receipt_receipt,
    "job_receipt_receipt",
    body="none",
    answer="json",
)
_JOBS_CANCEL = Operation(
    _jobs_cancel,
    "jobs_cancel",
    body="none",
    answer="json",
)
_APP_LINK = Operation(
    _app_link, "app_link", body=AppLinkBody, answer="json", confirm=True
)
_APP_LINKS = Operation(
    _app_links,
    "app_links",
    body="none",
    answer="json",
)
_APP_LIST = Operation(
    _app_list,
    "app_list",
    body="none",
    answer="json",
)
_APP_METADATA = Operation(
    _app_metadata,
    "app_metadata",
    body=MetadataBody,
    answer="json",
)
_APP_METHOD = Operation(
    _app_method,
    "app_method",
    body=AppMethodJsonBody,
    answer="json",
    confirm=True,
    retry_requires="idempotencyKey",
)
_APP_MOVE = Operation(
    _app_move, "app_move", body=AppMoveBody, answer="json", confirm=True
)
_APP_OPENAPI = Operation(
    _app_openapi,
    "app_openapi",
    body="none",
    answer="json",
)
_APP_ORIGIN_ADD = Operation(
    _app_origin_add,
    "app_origin_add",
    body=AppOriginAddBody,
    answer="json",
    confirm=True,
)
_APP_ORIGIN_REMOVE = Operation(
    _app_origin_remove,
    "app_origin_remove",
    body=AppOriginRemoveBody,
    answer="json",
    confirm=True,
)
_APP_ORIGINS = Operation(
    _app_origins,
    "app_origins",
    body="none",
    answer="json",
)
_APP_OUTBOUND_LOG = Operation(
    _app_outbound_log,
    "app_outbound_log",
    body="none",
    answer="json",
)
_APP_POLICY = Operation(
    _app_policy,
    "app_policy",
    body="none",
    answer="json",
)
_APP_POLICY_SET = Operation(
    _app_policy_set,
    "app_policy_set",
    body=UpgradePolicyBody,
    answer="json",
    confirm=True,
)
_PRESENCE_GET = Operation(
    _presence_get,
    "presence_get",
    body="none",
    answer="json",
)
_PRESENCE_PUBLISH = Operation(
    _presence_publish,
    "presence_publish",
    body=PresencePublishBody,
    answer="json",
)
_PUBLIC_LINK_BODIES = Operation(
    _public_link_bodies,
    "public_link_bodies",
    body=PublicLinkBodiesBody,
    answer="json",
    confirm=True,
)
_PUBLIC_LINK_CREATE = Operation(
    _public_link_create,
    "public_link_create",
    body=PublicLinkCreateBody,
    answer="json",
    confirm=True,
)
_PUBLIC_LINK_LIST = Operation(
    _public_link_list,
    "public_link_list",
    body="none",
    answer="json",
)
_PUBLIC_LINK_REVOKE = Operation(
    _public_link_revoke,
    "public_link_revoke",
    body=ConfirmOnly,
    answer="json",
    confirm=True,
)
_PUBLIC_VIEW_READ = Operation(
    _public_view_read,
    "public_view_read",
    body="none",
    answer="bytes",
)
_APP_RUN = Operation(
    _app_run,
    "app_run",
    body="none",
    answer="json",
)
_APP_RUNS = Operation(
    _app_runs,
    "app_runs",
    body="none",
    answer="json",
)
_APP_SECRET_CLEAR = Operation(
    _app_secret_clear, "app_secret_clear", body=ConfirmOnly, answer="json", confirm=True
)
_APP_SECRET_SET = Operation(
    _app_secret_set,
    "app_secret_set",
    body=AppSecretSetBody,
    answer="json",
    confirm=True,
)
_APP_SECRETS = Operation(
    _app_secrets,
    "app_secrets",
    body="none",
    answer="json",
)
_APP_SET_EGRESS = Operation(
    _app_set_egress,
    "app_set_egress",
    body=AppSetEgressBody,
    answer="json",
    confirm=True,
)
_APP_STORAGE = Operation(
    _app_storage,
    "app_storage",
    body="none",
    answer="json",
)
_APP_TRANSFER = Operation(
    _app_transfer, "app_transfer", body=AppTransferBody, answer="json", confirm=True
)
_APP_UNDELEGATE = Operation(
    _app_undelegate,
    "app_undelegate",
    body="none",
    answer="json",
)
_APP_UNDO = Operation(
    _app_undo, "app_undo", body=AppUndoBody, answer="json", confirm=True
)
_APP_UNDO_VIEW = Operation(
    _app_undo_view,
    "app_undo_view",
    body="none",
    answer="json",
)
_APP_UNLINK = Operation(
    _app_unlink, "app_unlink", body=AppUnlinkBody, answer="json", confirm=True
)
_APP_UPDATE = Operation(
    _app_update,
    "app_update",
    body="none",
    answer="json",
)
_APP_UPGRADE = Operation(
    _app_upgrade, "app_upgrade", body=AppUpgradeBody, answer="json", confirm=True
)
_APP_UPGRADE_UNIT = Operation(
    _app_upgrade_unit,
    "app_upgrade_unit",
    body=AppUpgradeUnitBody,
    answer="json",
    confirm=True,
)
_APP_USAGE = Operation(
    _app_usage,
    "app_usage",
    body="none",
    answer="json",
)
_VIEWS = Operation(_views, "views", body=ViewsBody, answer="json", repeatable=True)
_WATCH_ADD = Operation(
    _watch_add,
    "watch_add",
    body=WatchAddBody,
    answer="json",
)
_WATCH_REMOVE = Operation(
    _watch_remove,
    "watch_remove",
    body="none",
    answer="json",
)
_APP_XCALLS = Operation(
    _app_xcalls,
    "app_xcalls",
    body="none",
    answer="json",
)


class Apps(Group):
    """`client.apps`: the operations core's document groups as `apps`."""

    def abi(self, *, app):
        """An app's ABI (`GET /apps/{app}/abi`, `app_abi`).

        The ABI its bundle embeds: methods, events, errors and state. `abi` is the bundle's own document, free-form here: its format is the ABI's, not this API's.

        **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

        Args:
            app: path

        Returns: AppAbi
        """
        return self._run(_APP_ABI, (app,), {}, None)

    def access(self, *, app, grants):
        """Set who may reach an app (`POST /apps/{app}/access`, `app_access`).

        `grants` replace the instance's grant list (#Grant; empty: the owner alone). Its owner, or whoever manages the organization's apps (on each team it admits, before and after). A package-bound session: only its own package's app, from one of its package's teams to another.

        **Who:** a passkey session (an API key is refused).

        Args:
            app: path
            grants: body `grants`

        Returns: AppAccessResponse200
        """
        return self._run(_APP_ACCESS, (app,), {}, {"grants": grants})

    def approve_upgrade(self, *, app, package=UNSET, version, unit=UNSET, confirm=None):
        """Approve a red update first, for a second approver to apply (`POST /apps/{app}/upgrade-approvals`, `app_approve_upgrade`).

        Where the app's policy asks for a second approver (`409 ONE_APPROVAL` otherwise, and for a green update), a red update needs two distinct owners or admins of its organization: this logs the first approval, its own consent over `<app> / __approve_upgrade / { package, version, targets, class }` (the class the classifier gives now, over the unit with `unit`). Another owner or admin then applies it with `POST /apps/{app}/upgrade` (or `/upgrade-unit` for a unit's approval), which until then answers `409 SECOND_APPROVAL_REQUIRED`. One waits per app, for a week at most; a newer one replaces it, and another approver's of the same update is `409 APPROVAL_PENDING` (apply it instead).

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            app: path
            package: body `package`
            version: body `version`
            unit: body `unit`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: ApprovalLogged
        """
        return self._run(
            _APP_APPROVE_UPGRADE,
            (app,),
            {},
            {"package": package, "version": version, "unit": unit},
            confirm=confirm,
        )

    def attestation(self, *, app, nonce):
        """Every replica's receipt-key attestation (`GET /apps/{app}/attestation`, `app_attestation`).

        Each replica's `/attestation?purpose=receipts` for `nonce` (32 bytes, hex), or why it could not be had (`error`), and `cluster`, the cluster id each quote binds (with the replica's `node`): the documents are fetched in the clear, so their own `cluster` and `node` fields count for nothing. Any other query parameter is ignored.

        **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

        Args:
            app: path
            nonce: query

        Returns: AppAttestations
        """
        return self._run(_APP_ATTESTATION, (app,), {"nonce": nonce}, None)

    def bytes_egress_log(self, *, app, cursor=UNSET, limit=UNSET):
        """An app's bytes egress log (`GET /apps/{app}/egress/bytes/log`, `bytes_egress_log`).

        Every stream that started to a caller outside the instance, as core logged it (the app cannot write or drop a row), the last 1,000; the app's owner or an admin of its organization.

        **Who:** an account holder (a passkey session not bound to an app's frontend).

        Args:
            app: path
            cursor: query
            limit: query

        Returns: BytesEgressLog
        """
        return self._run(
            _BYTES_EGRESS_LOG, (app,), {"cursor": cursor, "limit": limit}, None
        )

    def bytes_egress_read(self, *, app):
        """Whether an app allows public file links (`GET /apps/{app}/egress/bytes`, `bytes_egress_read`).

        Whether the app's release declares `bytes.egress` and whether "Allow public file links" is on: whether callers outside the instance's grants may receive the app's bytes (`on`: declared and switched on; the owner, members and callers its grants admit stream regardless), and the switch as last set (none while it never was: off); the app's owner or any member of its organization, a member getting no `switch`, and `canChange` saying whether the caller may change it. An app's own page (a session bound to its package) reads its package's instances; another package's instance is `404`. It asks for the change on the consent page (`kind: setBytesEgress`), because `POST` refuses it.

        **Who:** a passkey session (an API key is refused).

        Args:
            app: path

        Returns: BytesEgress
        """
        return self._run(_BYTES_EGRESS_READ, (app,), {}, None)

    def bytes_egress_set(self, *, app, on, confirm=None):
        """Allow or stop public file links for an app (`POST /apps/{app}/egress/bytes`, `bytes_egress_set`).

        "Allow public file links": whether a view's stream may go to a caller outside the instance, one neither the owner, a member of its organization nor admitted by its grants (an account its `team`, `account` or `anyone` grant reaches, a `site` session): off on every new install, even when the release declares `bytes.egress`; while off or undeclared such a stream is `404`, and the streams of callers inside are never affected, logged or limited. The app's owner or an admin of its organization, with a passkey over `{ on }` either way (`412` first; the retry's body adds `confirm`). Turning it on for a release that does not declare it is `409 BYTES_EGRESS_NOT_DECLARED`.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            app: path
            on: body `on`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: Logged
        """
        return self._run(_BYTES_EGRESS_SET, (app,), {}, {"on": on}, confirm=confirm)

    def call(
        self,
        *,
        app,
        method,
        args=UNSET,
        idempotency_key=UNSET,
        max_usage=UNSET,
        confirm=None,
    ):
        """Call a method (`POST /apps/{app}/intents`, `intents`).

        A logged call: the result, the events of the call the caller receives, and the answering node's receipt. A `confirm` method answers `412` first. An app error is `422 APP_ERROR` with `details { index, code, fields }`; a trap `422 TRAP`. `args`, `result` and each event's `data` are the app's own JSON, free-form here: the app's ABI (`GET /apps/{app}/abi`, or its OpenAPI document) types them. An `idempotencyKey` starting `node:apikey:` (an API key's follow-ups) or `page:` (a page session's keys) is the node's own: `400 RESERVED_IDEMPOTENCY_KEY`. `maxUsage` (two decimal strings) is the compute the call allows what it starts: the one run group the call may create gets at most this budget, and no xcall carries it on; a figure that is zero, not a decimal string, past its bound (10^18 fuel, 10^11 ms) or missing is `400 BAD_MAX_USAGE`.

        **Who:** whoever the app's grants admit (`anyone`: any signed-in account). **Step-up:** when the method is a `confirm` method of the app's ABI, answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            app: path
            method: body `method`
            args: body `args`
            idempotency_key: body `idempotencyKey`
            max_usage: body `maxUsage`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: IntentResult
        """
        return self._run(
            _INTENTS,
            (app,),
            {},
            {
                "method": method,
                "args": args,
                "idempotencyKey": idempotency_key,
                "maxUsage": max_usage,
            },
            confirm=confirm,
        )

    def create(
        self,
        *,
        name=UNSET,
        bundle=UNSET,
        package=UNSET,
        version=UNSET,
        service=UNSET,
        org=UNSET,
        new_org=UNSET,
        grants=UNSET,
        init_args=UNSET,
        metadata=UNSET,
        deployment=UNSET,
    ):
        """Create an app instance (`POST /apps`, `app_create`).

        From a release (`package`, `version`, `service`), a deployment's offer (`deployment`), or an uploaded `bundle`. Every app is in an organization, chosen by the release's signed `instanceOrg` (a raw bundle: `either`): `standalone` makes a new organization with the instance (its name `newOrg.name`, else the instance's), and naming `org` is `400 STANDALONE_INSTANCE`; `org` goes into `org`, else the caller's only organization (`400 ORG_REQUIRED` with several, `409 NO_ORGANIZATION` with none; `newOrg` is `400 ORG_INSTANCE`); `either` goes into `org`, a new one when `newOrg` asks, else the caller's only one, else (none) a new one, `400 ORG_REQUIRED` with several. `grants` say who reaches it (#Grant; absent: the organization; empty: the owner alone; the single `access` mode of earlier releases is `400 ACCESS_REMOVED`, never read as no grants). `initArgs` go to the app's `init` and `metadata` is kept as given (both free-form JSON; `unit` in an instance from a deployment's `metadata` is `400 BAD_REQUEST`, the node's mark on the apps a release creates). An instance from a deployment past the cap the operator set on it is refused `429 QUOTA_EXCEEDED` before its organization or any app is made. Answers once `init` committed; `compute` says whether the app has a compute component.

        **Who:** an installer (an account holder, or an unscoped API key that is not read-only).

        Args:
            name: body `name`
            bundle: body `bundle`
            package: body `package`
            version: body `version`
            service: body `service`
            org: body `org`
            new_org: body `newOrg`
            grants: body `grants`
            init_args: body `initArgs`
            metadata: body `metadata`
            deployment: body `deployment`

        Returns: AppCreated
        """
        return self._run(
            _APP_CREATE,
            (),
            {},
            {
                "name": name,
                "bundle": bundle,
                "package": package,
                "version": version,
                "service": service,
                "org": org,
                "newOrg": new_org,
                "grants": grants,
                "initArgs": init_args,
                "metadata": metadata,
                "deployment": deployment,
            },
        )

    def delegate(self, *, app, target, confirm=None):
        """Let an app call another as you (`PUT /apps/{app}/delegations/{target}`, `app_delegate`).

        The methods of `target` that the release `app` runs lists for `target`'s package in its signed `uses` (`methods`), with your passkey over exactly those. You must reach both apps, which are in one organization. From then on, when `app` calls one of those methods while serving you, `target` runs it with you as the caller and reads `env::via()` = `app`; without the grant a call of a listed method is refused `DELEGATION_REQUIRED`, never run as `app`; a method not listed runs as `app`. A method that needs your passkey confirmation is still refused there. `409 NOTHING_TO_DELEGATE` when the release lists none. A session opened on an app's frontend is refused (`403`): the app asks on the consent page instead (`POST /consent/requests { kind: "delegate" }`).

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            app: path
            target: path
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: DelegationMade
        """
        return self._run(
            _APP_DELEGATE,
            (
                app,
                target,
            ),
            {},
            {},
            confirm=confirm,
        )

    def delegations(self, *, app, cursor=UNSET, limit=UNSET):
        """What you let an app do as you (`GET /apps/{app}/delegations`, `app_delegations`).

        The apps you let this app call as you, each with the methods (`SetDelegation`). A session bound to an app's frontend reads its own app's only.

        **Who:** signed in (a session or an API key).

        Args:
            app: path
            cursor: query
            limit: query

        Returns: Delegations
        """
        return self._run(
            _APP_DELEGATIONS, (app,), {"cursor": cursor, "limit": limit}, None
        )

    def delete(self, *, app):
        """Delete an app (`DELETE /apps/{app}`, `app_delete`).

        The owner or an organization admin. An instance whose release created apps with it (`uses` with `mode: create`, its `links`) is deleted with every one of them, theirs included, listed in `members`; a member is not deleted alone while its instance stands (`409 UNIT_MEMBER`), unless the release the instance runs does not use it (an upgrade made it and then failed, or a newer release dropped it): then it goes alone, its link with it, from cluster version 1.0.2, for one who may delete the instance too.

        **Who:** a passkey session (an API key is refused).

        Args:
            app: path

        Returns: AppDeleted
        """
        return self._run(_APP_DELETE, (app,), {}, None)

    def egress(self, *, app):
        """Where an app's unit may send data (`GET /apps/{app}/egress`, `app_egress`).

        For whoever may read the app (`GET /apps/{app}`'s rule). `destinations`: every destination (`outbound` prefix, and a declared secret's host no prefix names) of the release the instance runs and of each app it created with it (`links`, transitively; never an attached app), sorted; empty when no data leaves Calimero. An external endpoint, a TEE included, is listed like any other: the platform never vouches for one (an app that trusts one verifies it in its own code). `members`: each member by its path (`<name>`, a member's own `<name>/<name>`) with its app id, release, signer and own destinations. A development bundle declares none. `egress`: `off` while its organization (`offBy: organization`) or the instance (`instance`) turned egress off (`offBy` and `summary` are absent while it is on), when none of the destinations is reached and `summary` says the app cannot send data outside the cluster, naming the origins its page can still connect to (`frontend.connect`), which the switch does not cover.

        **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

        Args:
            app: path

        Returns: EgressView
        """
        return self._run(_APP_EGRESS, (app,), {}, None)

    def embed_sites_get(self, *, app):
        """The websites that may frame an instance's pages (`GET /apps/{app}/embed-sites`, `embed_sites_get`).

        For whoever manages the instance (its owner or an admin of its organization): the websites they named (`sites`, in the order given) and whether its organization allows embedding (`allowEmbedding`). A page is framed by one of them only where the release the instance runs marks it (`frontend.embed`) and only on the instance's route, `/app/{app}/{path}` of the package's frontend host.

        **Who:** an account holder (a passkey session not bound to an app's frontend).

        Args:
            app: path

        Returns: EmbedSites
        """
        return self._run(_EMBED_SITES_GET, (app,), {}, None)

    def embed_sites_set(self, *, app, sites, confirm=None):
        """Name the websites that may frame an instance's pages (`PUT /apps/{app}/embed-sites`, `embed_sites_set`).

        The whole list, replacing the one before; empty: no website frames the instance. Each is an origin as `frontend.connect` writes one: `https://` and a lowercase DNS name of two labels or more, its leftmost label optionally `*` (every subdomain), with no port or path; at most 16 (a wildcard counts as one), none twice (`400 BAD_EMBED_SITE`, `400 TOO_MANY_EMBED_SITES`, before the step-up). The pages the instance's release marks (`frontend.embed`) are then served on its route, `/app/{app}/{path}` of the package's frontend host, with `frame-ancestors 'self'` and these websites, while its organization allows embedding (`allowEmbedding`). Whoever manages the instance (its owner or an admin of its organization); needs a cluster version that brings `embedSites`. `412` first.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            app: path
            sites: body `sites`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: EmbedSites
        """
        return self._run(
            _EMBED_SITES_SET, (app,), {}, {"sites": sites}, confirm=confirm
        )

    def export_app(self, *, app, joint_account=UNSET, to=UNSET, confirm=None):
        """Export the whole app (`POST /apps/{app}/export`, `export_app`).

        The app's owner or an admin of its organization, with a passkey over this export (`412` first; the retry's body adds `confirm`), and never an API key (`403`, whatever its scope). Anyone else is refused as `GET /apps/{app}/egress/bytes/log` refuses them. 30 a minute per account, one at a time per app (`503 BUSY`), and at most `maxExportStreamsPerNode` exports at once on a node, 32 unless an operator sets it (`429 RATE_LIMITED`, with `Retry-After`). An app of more than 200,000 files, 8 GiB of state or whose state takes over ten minutes to read is `413 TOO_LARGE`. The step-up is checked last, so a refusal above (`429`, or `503` from a node that does not host the app or whose copy is behind) leaves the passkey approval unused. No app code runs, and the egress switch does not apply. Answers `Content-Type: application/vnd.calimero.stream` as a streamed view does (its record, the bytes, the SHA-256 trailer), and the record also carries `manifest`: `{ app, index, atMs, state, refs, missing, complete }`, the log index the export is taken at, the app's state as a file of rows (`state`: id, size, SHA-256, segments), each file the app holds that may leave and whose segments could be had (`refs`: id, size, SHA-256, `contentType`, segments), the files whose segments could not be had (`missing`), and `complete`: `missing` is empty. The bytes are the state, then each ref in the manifest's order; a segment that cannot be had after the manifest was sent ends the body with an error, so a cut stream never looks whole. Never in the export: secrets, a run's logs and the files a run holds. A node that does not host the app answers `503`; one that cannot show within 2 s that it holds every write confirmed before the request answers `503 NOT_CAUGHT_UP`, and another replica may answer; `503` too from one that cannot show the caller still manages the app, and a stream already going stops when they no longer do. With `jointAccount`, a member exports for that joint account: the approval states who receives it (`to`, a member; the caller when left out), each member sends the same request naming the same `to` (`409 JOINT_APPROVALS_NEEDED` until enough did, and `needed: 0` for a member it is not for), and it streams once, to `to` alone: a stream cut short needs new approvals.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            app: path
            joint_account: body `jointAccount`
            to: body `to`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: File
        """
        return self._run(
            _EXPORT_APP,
            (app,),
            {},
            {"jointAccount": joint_account, "to": to},
            confirm=confirm,
        )

    def export_log(self, *, app, cursor=UNSET, limit=UNSET):
        """An app's export log (`GET /apps/{app}/export/log`, `export_log`).

        Every export made through `POST /apps/{app}/export` and `POST /apps/{app}/export/{reference}` by the app's owner or an organization member, as core logged it before any byte left (the app cannot write or drop a row), the last 1,000 (a single-file row goes before a whole-export row), with `by` as `account:<id>`, `refs` the file's id or for a whole export the state's SHA-256 followed by the first files, and `bytes`; the egress log holds none of them. The app's owner or an admin of its organization, and every member of a joint account that is either.

        **Who:** an account holder (a passkey session not bound to an app's frontend).

        Args:
            app: path
            cursor: query
            limit: query

        Returns: BytesEgressLog
        """
        return self._run(_EXPORT_LOG, (app,), {"cursor": cursor, "limit": limit}, None)

    def export_ref(
        self, *, app, reference, joint_account=UNSET, to=UNSET, confirm=None
    ):
        """Export one file of the app (`POST /apps/{app}/export/{reference}`, `export_ref`).

        The owner and the organization's members, 30 a minute per account (shared with the whole-app export), held to the files routes' reach rules: a key scoped to methods without `__blob` is `403`. One file the app holds, as a streamed view sends it: no app code, no egress switch. A file the app does not hold, one held by another app and one that may not leave are `404`. The stream stops when the caller stops being a member. A node streams at most `maxRefExportStreamsPerNode` single-file exports at once, 24 unless an operator sets it (`429 RATE_LIMITED`, with `Retry-After`). Where a joint account owns the organization, a member alone is `403`: its members export the file with `jointAccount`, as the whole app (`412`, then `409 JOINT_APPROVALS_NEEDED` until enough approved), to `to` alone, once.

        **Who:** signed in (a session or an API key). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            app: path
            reference: path
            joint_account: body `jointAccount`
            to: body `to`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: File
        """
        return self._run(
            _EXPORT_REF,
            (
                app,
                reference,
            ),
            {},
            {"jointAccount": joint_account, "to": to},
            confirm=confirm,
        )

    def get(self, *, app):
        """One app (`GET /apps/{app}`, `app_get`).

        `{app}` is an app id or its context id (`hex(SHA-256(app_id))`), here and on every `/apps/{app}` route. A guest sees only their own grant in `grants`.

        **Who:** signed in (a session or an API key).

        Args:
            app: path

        Returns: App
        """
        return self._run(_APP_GET, (app,), {}, None)

    def invite_create(
        self, *, app, ttl_secs=UNSET, uses=UNSET, scope=UNSET, confirm=None
    ):
        """Invite someone to an instance (`POST /apps/{app}/invites`, `app_invite_create`).

        A token whose redeemer is named on this instance only (an `account` grant: a guest, or a named member when they are a member of its organization; never added to the organization), `uses` times (1 to 1000, default 1) within `ttlSecs` (at most 90 days, default 7), on any instance. `scope` (opaque JSON, at most 256 bytes) goes on the grant it makes, for the app to read: the platform admits, the app scopes (one channel of a chat, say). Whoever may change the instance's access, whatever its guest switches say: they are judged when someone redeems it. At most 64 pending per instance. `412` first.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            app: path
            ttl_secs: body `ttlSecs`
            uses: body `uses`
            scope: body `scope`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: AppInviteMade
        """
        return self._run(
            _APP_INVITE_CREATE,
            (app,),
            {},
            {"ttlSecs": ttl_secs, "uses": uses, "scope": scope},
            confirm=confirm,
        )

    def invite_list(self, *, app, cursor=UNSET, limit=UNSET):
        """An instance's invites (`GET /apps/{app}/invites`, `app_invite_list`).

        For whoever may change its access: keys, terms and scope, never a token.

        **Who:** a passkey session (an API key is refused).

        Args:
            app: path
            cursor: query
            limit: query

        Returns: AppInviteList
        """
        return self._run(
            _APP_INVITE_LIST, (app,), {"cursor": cursor, "limit": limit}, None
        )

    def invite_revoke(self, *, app, key, confirm=None):
        """Revoke an instance invite (`DELETE /apps/{app}/invites/{key}`, `app_invite_revoke`).

        Its creator, or whoever may change the instance's access; `412` first.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            app: path
            key: path
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: AppInviteRevokeResponse200
        """
        return self._run(
            _APP_INVITE_REVOKE,
            (
                app,
                key,
            ),
            {},
            {},
            confirm=confirm,
        )

    def job_receipt_receipt(self, *, app, job, version=UNSET):
        """A job's receipt (`GET /apps/{app}/jobs/{job}/receipt`, `job_receipt_receipt`).

        The app's owner only, in a passkey session; an API key is refused. For a job that has ended with every run of it: the receipt, the answering node and its signature over it, by the node's receipt key. `version=2` adds what each job's report signs to its proofs (`job`) and each job node's attestation (`jobAttestations`); the default, `1`, leaves them out. The submitting app reads the same with `jobs.receipt`.

        **Who:** a passkey session (an API key is refused).

        Args:
            app: path
            job: path
            version: query

        Returns: SignedJobReceipt
        """
        return self._run(
            _JOB_RECEIPT_RECEIPT,
            (
                app,
                job,
            ),
            {"version": version},
            None,
        )

    def jobs_cancel(self, *, app, job):
        """Cancel a job (`POST /apps/{app}/jobs/{job}/cancel`, `jobs_cancel`).

        The app's owner only; an API key is refused. The job ends `cancelled` and its active runs stop; its pending deliveries still go out. The submitter cancels from the app with `jobs.cancel`.

        **Who:** a passkey session (an API key is refused).

        Args:
            app: path
            job: path

        Returns: JobCancelled
        """
        return self._run(
            _JOBS_CANCEL,
            (
                app,
                job,
            ),
            {},
            None,
        )

    def link(self, *, app, name, body_app, confirm=None):
        """Attach an app to one of an app's references (`PUT /apps/{app}/links/{name}`, `app_link`).

        `name` is an `attach` reference of the release the app runs, and `app` an app of the same organization that runs its package; the caller manages both. One outside the reference's range is attached anyway and answered `inRange: false`, and the consent page warns about it on later upgrades: an attached app is never upgraded with the instance. `env::linked(name)` answers it from the next run on. Answers the link as `GET /apps/{app}/links` lists it.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            app: path
            name: path
            body_app: body `app`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: LinkRow
        """
        return self._run(
            _APP_LINK,
            (
                app,
                name,
            ),
            {},
            {"app": body_app},
            confirm=confirm,
        )

    def links(self, *, app, cursor=UNSET, limit=UNSET):
        """List an app's links to the apps its release uses (`GET /apps/{app}/links`, `app_links`).

        One row per reference (`uses`) of the release the app runs, with the app linked under it: a member made with the instance (`mode: create`) or an app its owner attached (`mode: attach`), `null` when none. `version` is the release that app runs and `inRange` whether it is inside the reference's range (`null` with nothing linked). A link the release no longer names is listed with `package`, `range` and `mode` `null`.

        **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

        Args:
            app: path
            cursor: query
            limit: query

        Returns: AppLinkList
        """
        return self._run(_APP_LINKS, (app,), {"cursor": cursor, "limit": limit}, None)

    def list(self, *, package=UNSET, bundle=UNSET, cursor=UNSET, limit=UNSET):
        """Apps the caller reaches (`GET /apps`, `app_list`).

        The instances the caller reaches; one an `anyone` grant admits is listed only to its owner. On a node without a copy of an organization the listing can trail a membership change by the mirror's lag.

        **Who:** signed in (a session or an API key).

        Args:
            package: query
            bundle: query
            cursor: query
            limit: query

        Returns: AppList
        """
        return self._run(
            _APP_LIST,
            (),
            {"package": package, "bundle": bundle, "cursor": cursor, "limit": limit},
            None,
        )

    def metadata(self, *, app, metadata):
        """Set an app's metadata (`POST /apps/{app}/metadata`, `app_metadata`).

        The owner or an organization admin; 16 KiB at most. `metadata` is the caller's own JSON, free-form, kept as given.

        **Who:** signed in (a session or an API key).

        Args:
            app: path
            metadata: body `metadata`

        Returns: AppMetadataResponse200
        """
        return self._run(_APP_METADATA, (app,), {}, {"metadata": metadata})

    def method(
        self,
        *,
        app,
        method,
        args=UNSET,
        idempotency_key=UNSET,
        consistency=UNSET,
        min_index=UNSET,
        max_usage=UNSET,
        confirm=None,
    ):
        """Call a method by its path (`POST /apps/{app}/methods/{method}`, `app_method`).

        The body of `/intents` or `/views` without `method`, which the path names, as the app's OpenAPI document lists it: a view the running bundle's ABI declares (without `confirm`) is answered as `/views`, anything else as `/intents`, with that route's gate, step-up and limits. Retry-safe as a view always, as a call with `idempotencyKey`. `args`, `result` and each event's `data` are the app's own JSON, free-form here: the app's ABI (`GET /apps/{app}/abi`, or its OpenAPI document) types them. A body of any media type but JSON is the call's byte body, up to 16 MiB: a method marked `acceptsBody` in the ABI takes it (any other is `400 NO_BODY_EXPECTED`, a view included), the node stores it as a file of the app, charged to the app's payer, on a majority of its replicas before the method runs, and `bytes.body` answers the file's id in that run. The args go in the `X-Calimero-Args` header (base64url JSON, at most 8 KiB; `400 BAD_ARGS_HEADER`) and the idempotency key in `Idempotency-Key`. A body no majority took is `503 BYTES_UNAVAILABLE` with `Retry-After`: nothing is logged and the key is not spent. A key already spent answers only the body it was spent on: another body, or none, is `409 KEY_BODY_MISMATCH`. A body the method does not store is collected as an unreferenced file is, and each such body counts as at least 16 MiB: an account whose bodies no call kept came to 256 MiB in the last day, per app, is refused another, as is any account once the app's came to 4 GiB: `429 TOO_MANY_UNUSED_BODIES`. A view that answers a stream is answered as `/views` does.

        **Who:** whoever the app's grants admit (`anyone`: any signed-in account). **Step-up:** when the method is a `confirm` method of the app's ABI, answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            app: path
            method: path
            args: body `args`
            idempotency_key: body `idempotencyKey`
            consistency: body `consistency`
            min_index: body `minIndex`
            max_usage: body `maxUsage`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: MethodResult
        """
        return self._run(
            _APP_METHOD,
            (
                app,
                method,
            ),
            {},
            {
                "args": args,
                "idempotencyKey": idempotency_key,
                "consistency": consistency,
                "minIndex": min_index,
                "maxUsage": max_usage,
            },
            confirm=confirm,
        )

    def move(self, *, app, to_org, bring_members=UNSET, confirm=None):
        """Move an app to another organization (`POST /apps/{app}/move`, `app_move`).

        Its data where it is; its files, runs and quotas go to the target, its `org` or app-team grant becomes the target's app team of its package. `bringMembers` adds the source's members who reach it, capped at `member`. `from` is the organization it left, `null` for an app of the caller's own; `added` the accounts brought; `revokedInvites` how many invites to its old team were withdrawn.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            app: path
            to_org: body `toOrg`
            bring_members: body `bringMembers`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: AppMoved
        """
        return self._run(
            _APP_MOVE,
            (app,),
            {},
            {"toOrg": to_org, "bringMembers": bring_members},
            confirm=confirm,
        )

    def openapi(self, *, app):
        """An app's OpenAPI document (`GET /apps/{app}/openapi.json`, `app_openapi`).

        Generated from the ABI of the bundle the app runs, under the access `/abi` has: one `POST /apps/{app}/methods/{method}` per method, with its arguments, result and errors. Free-form here: it is a document of its own, which a client reads as OpenAPI.

        **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

        Args:
            app: path

        Returns: AppOpenApi
        """
        return self._run(_APP_OPENAPI, (app,), {}, None)

    def origin_add(self, *, app, origin, rp_id=UNSET, confirm=None):
        """Register a web origin for an instance (`POST /apps/{app}/origins`, `app_origin_add`).

        By whoever manages the instance (its owner or an admin of its organization), with a passkey step-up over `{ origin, rpId }`. The origin's domain must publish the TXT record `_calimero.{host}` = `calimero-origin=org:{org}`, which the `422 ORIGIN_NOT_PROVEN` names (a `localhost` name needs none; a development node asks for none). A passkey ceremony there opens a session bound to the instance's package that reaches this instance alone; what the account may do in it is the instance's grants'. Answers the origin as registered (the one already there, when the same origin is registered again).

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            app: path
            origin: body `origin`
            rp_id: body `rpId`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: PackageOrigin
        """
        return self._run(
            _APP_ORIGIN_ADD,
            (app,),
            {},
            {"origin": origin, "rpId": rp_id},
            confirm=confirm,
        )

    def origin_remove(self, *, app, origin, confirm=None):
        """Remove an instance's web origin (`DELETE /apps/{app}/origins`, `app_origin_remove`).

        Whoever manages the instance, with a passkey step-up. The sessions opened there end.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            app: path
            origin: body `origin`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: OriginRemoved
        """
        return self._run(
            _APP_ORIGIN_REMOVE, (app,), {}, {"origin": origin}, confirm=confirm
        )

    def origins(self, *, app, cursor=UNSET, limit=UNSET):
        """An instance's web origins (`GET /apps/{app}/origins`, `app_origins`).

        The web origins its managers registered for the instance: a site of their own whose people sign in there, with passkeys of its own rp-id, and reach this instance alone.

        **Who:** an account holder (a passkey session not bound to an app's frontend).

        Args:
            app: path
            cursor: query
            limit: query

        Returns: AppOriginList
        """
        return self._run(_APP_ORIGINS, (app,), {"cursor": cursor, "limit": limit}, None)

    def outbound_log(self, *, app, cursor=UNSET, limit=UNSET):
        """An app's outbound requests (`GET /apps/{app}/outbound-log`, `app_outbound_log`).

        The owner or an organization admin: the outbound HTTPS requests the instance's runs made, sent or refused, newest first, at most 100 (`MAX_AUDIT_ENTRIES`) and none older than 7 days (`AUDIT_RETENTION_MS`). Each replica keeps those its own runs made, in memory, until it restarts; `partial` says a replica did not answer. An entry holds no secret value, body, query string or header.

        **Who:** signed in (a session or an API key).

        Args:
            app: path
            cursor: query
            limit: query

        Returns: OutboundLog
        """
        return self._run(
            _APP_OUTBOUND_LOG, (app,), {"cursor": cursor, "limit": limit}, None
        )

    def policy(self, *, app):
        """The update policy an app follows (`GET /apps/{app}/upgrade-policy`, `app_policy`).

        For whoever may read the app. Its own policy where an owner or admin set one, else its organization's, else the defaults: nothing updates on its own, one approval applies an update.

        **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

        Args:
            app: path

        Returns: PolicyView
        """
        return self._run(_APP_POLICY, (app,), {}, None)

    def policy_set(self, *, app, policy=UNSET, confirm=None):
        """Set an app's own update policy (`POST /apps/{app}/upgrade-policy`, `app_policy_set`).

        An owner or admin of the app's organization, with a step-up over `org:<org> / __set_upgrade_policy / { app, policy }`. `policy: null` (or left out) drops it: the app follows its organization's again. `holdHours` outside 24 to 168 is `400 BAD_UPGRADE_POLICY` before the step-up. A move to another organization drops it.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            app: path
            policy: body `policy`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: PolicyView
        """
        return self._run(
            _APP_POLICY_SET, (app,), {}, {"policy": policy}, confirm=confirm
        )

    def presence_get(self, *, app):
        """Who is present (`GET /apps/{app}/presence`, `presence_get`).

        One entry per present device (a session's passkey, or an API key): its account, device and state (hex). A visitor through one of the instance's public links, where its release declares `visitors.presence`, sees only the members' entries addressed to it (`403 VISITOR_ONLY` where the release does not, `409 FEATURE_NOT_ACTIVE` below the cluster version that brings `visitorPresence`); each request takes one of the link's `ratePerMinute` (`429 TOO_MANY_VISITS`).

        **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

        Args:
            app: path

        Returns: PresenceList
        """
        return self._run(_PRESENCE_GET, (app,), {}, None)

    def presence_publish(self, *, app, seq, state=UNSET, to=UNSET):
        """Publish presence (`POST /apps/{app}/presence`, `presence_publish`).

        The caller's presence state (hex), in sequence; not logged. A `null` (or absent) `state` retracts it. A member's `to` (at most 16 visitor keys, 64 lowercase hex) addresses the entry to those visitors too, once the cluster version brings `visitorPresence` (`409 FEATURE_NOT_ACTIVE` before). A visitor through one of the instance's public links publishes as `(visitor:<key>, link:<link>)`, where the release declares `visitors.presence`: members see it, no visitor does, and it addresses no one (`400 BAD_REQUEST` with `to`).

        **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

        Args:
            app: path
            seq: body `seq`
            state: body `state`
            to: body `to`

        Returns: PresencePublishResponse200
        """
        return self._run(
            _PRESENCE_PUBLISH, (app,), {}, {"seq": seq, "state": state, "to": to}
        )

    def public_link_bodies(self, *, app, link, max_body_bytes, confirm=None):
        """Set the bodies a public link takes (`POST /apps/{app}/public-links/{link}`, `public_link_bodies`).

        `maxBodyBytes` (0 to 16 MiB; 0: none) is the largest byte body one visitor's call may send through the link, to a method that takes visitors' bodies in a release that declares `visitors.bodies`. Whoever may change the instance's access; needs a cluster version that brings `visitorBodies`. The link keeps its other terms. `412` first.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            app: path
            link: path
            max_body_bytes: body `maxBodyBytes`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: PublicLinkBodiesResponse200
        """
        return self._run(
            _PUBLIC_LINK_BODIES,
            (
                app,
                link,
            ),
            {},
            {"maxBodyBytes": max_body_bytes},
            confirm=confirm,
        )

    def public_link_create(
        self,
        *,
        app,
        label=UNSET,
        expires_at=UNSET,
        rate_per_minute=UNSET,
        max_body_bytes=UNSET,
        confirm=None,
    ):
        """Make a public link of an instance (`POST /apps/{app}/public-links`, `public_link_create`).

        A link whose token lets anyone call the instance's `#[app::public]` methods as an anonymous visitor (`Caller::Visitor { link, key }`), whatever its access: send `Authorization: Bearer vis1.<token>.<visitor key>.<at>.<signature>`, the visitor's own Ed25519 key (64 hex) signing `"calimero.visitor.v1\\0" ‖ link ‖ 0 ‖ key ‖ 0 ‖ at` (hex) with `at` within 5 minutes of the node's clock. Whoever may change the instance's access, while its organization allows public links (`409 PUBLIC_LINKS_OFF`). `ratePerMinute` (1 to 600, default 60) bounds each visitor's calls on each node; `expiresAt` (Unix seconds) is optional. `maxBodyBytes` (default 0, at most 16 MiB) is the largest byte body one visitor's call may send through it, to a method that takes visitors' bodies in a release that declares `visitors.bodies`; more than 0 needs a cluster version that brings `visitorBodies` (`409 FEATURE_NOT_ACTIVE`). The token is answered once; the log keeps only its public key (`link`). At most 16 per instance. `412` first;

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            app: path
            label: body `label`
            expires_at: body `expiresAt`
            rate_per_minute: body `ratePerMinute`
            max_body_bytes: body `maxBodyBytes`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: PublicLinkMade
        """
        return self._run(
            _PUBLIC_LINK_CREATE,
            (app,),
            {},
            {
                "label": label,
                "expiresAt": expires_at,
                "ratePerMinute": rate_per_minute,
                "maxBodyBytes": max_body_bytes,
            },
            confirm=confirm,
        )

    def public_link_list(self, *, app, cursor=UNSET, limit=UNSET):
        """An instance's public links (`GET /apps/{app}/public-links`, `public_link_list`).

        For whoever may change its access: each link's key, terms and creator, never a token.

        **Who:** a passkey session (an API key is refused).

        Args:
            app: path
            cursor: query
            limit: query

        Returns: PublicLinks
        """
        return self._run(
            _PUBLIC_LINK_LIST, (app,), {"cursor": cursor, "limit": limit}, None
        )

    def public_link_revoke(self, *, app, link, confirm=None):
        """Revoke a public link (`DELETE /apps/{app}/public-links/{link}`, `public_link_revoke`).

        Its creator, or whoever may change the instance's access; it admits nobody from the next request. `412` first.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            app: path
            link: path
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: PublicLinkRevokeResponse200
        """
        return self._run(
            _PUBLIC_LINK_REVOKE,
            (
                app,
                link,
            ),
            {},
            {},
            confirm=confirm,
        )

    def public_view_read(self, *, app, method, args=UNSET, min_index=UNSET):
        """Read a public view (`GET /apps/{app}/public/{method}`, `public_view_read`).

        A view the app's release marks `public_view`, run as an anonymous visitor with no credentials: a value answers as JSON (at most 64 KiB, `413 TOO_LARGE`), a stream as its bytes with the first file's content type (`application/octet-stream` for none). Egress: the release declares `bytes.egress` and the owner has "Allow public file links" on, else `404` with no hint whether the method exists, as for a method not marked `public_view`. `args` is the view's arguments as URL-encoded JSON (at most 16 KiB of query; `400 BAD_QUERY`), `minIndex` an entry the view waits for (`503 NOT_CAUGHT_UP`). Also served in the clear (a `GET` or `HEAD` outside the sealed channel, `Access-Control-Allow-Origin: *`), so a browser's `<img>` reads it; every answer carries `Content-Security-Policy: sandbox; default-src 'none'` and `X-Content-Type-Options: nosniff`, and a success is cached at most 60 s. A stream is logged in the egress log as `public` and is cut when the owner turns egress off. A read that reaches a marked method of an app this node holds open takes from 600 a minute per app on each node and 6,000 per node (`429 TOO_MANY_READS`); each default read is served through the app's leader, which carries the sum over nodes. A value is not logged or counted, so with the switch on up to about 37.5 MiB a minute per app per node (600 values of 64 KiB) leave unlogged; streams are logged. The operator rate-limits per client at the TLS front. A `HEAD` of a stream sends its headers only: no body, no stream slot, no log row. Anything short of a declaring app, a marked method and the switch on (as this node holds it) is the same `404`, before `args` is read and before a read token is taken. Any other method is `405`; `Range` is not supported.

        **Who:** anyone.

        Args:
            app: path
            method: path
            args: query
            min_index: query

        Returns: File
        """
        return self._run(
            _PUBLIC_VIEW_READ,
            (
                app,
                method,
            ),
            {"args": args, "min_index": min_index},
            None,
        )

    def run(self, *, app, run):
        """One compute run (`GET /apps/{app}/runs/{run}`, `app_run`).

        Its record without arguments or keys: method, state, `cancelRequested`, `startTsMs`, attempts, input and output ids (sizes and SHA-256 only for callers who may list the app's files), usage, and `progress` as the leader last polled it.

        **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

        Args:
            app: path
            run: path

        Returns: Run
        """
        return self._run(
            _APP_RUN,
            (
                app,
                run,
            ),
            {},
            None,
        )

    def runs(self, *, app, cursor=UNSET, limit=UNSET):
        """An app's compute runs (`GET /apps/{app}/runs`, `app_runs`).

        Newest first.

        **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

        Args:
            app: path
            cursor: query
            limit: query

        Returns: RunList
        """
        return self._run(_APP_RUNS, (app,), {"cursor": cursor, "limit": limit}, None)

    def secret_clear(self, *, app, name, confirm=None):
        """Remove an app's own value of a secret (`DELETE /apps/{app}/secrets/{name}`, `app_secret_clear`).

        The operator's value applies again. Same rules as setting one; a step-up over `{ name }`.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            app: path
            name: path
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: SecretCleared
        """
        return self._run(
            _APP_SECRET_CLEAR,
            (
                app,
                name,
            ),
            {},
            {},
            confirm=confirm,
        )

    def secret_set(self, *, app, name, value, confirm=None):
        """Set an app's own value of a declared secret (`PUT /apps/{app}/secrets/{name}`, `app_secret_set`).

        Attached by the node only where the secret's binding says (its host, header or body field), never shown again (`app_secrets` answers its fingerprint), kept in the app's log on its replicas, out of the app's own reach. The owner, or whoever manages the organization's apps, with a step-up over `{ name, fingerprint }`: the value is never in the consent. `404` for a name the release does not declare; `403 SECRET_MANAGED`, before any step-up, for one a secret of the cluster operator's covers (`managed` in `app_secrets`); 1 to 4,096 bytes (`400 BAD_SECRET`); `409 CLUSTER_NOT_UPGRADED` while a node runs an earlier release.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            app: path
            name: path
            value: body `value`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: SecretSet
        """
        return self._run(
            _APP_SECRET_SET,
            (
                app,
                name,
            ),
            {},
            {"value": value},
            confirm=confirm,
        )

    def secrets(self, *, app):
        """The secrets an app's release declares (`GET /apps/{app}/secrets`, `app_secrets`).

        At most `MAX_SECRETS` (16) rows, the most a release declares, so not paged. For each secret the release the instance runs declares (its signed manifest's `secrets`): its binding, the one `host`, the path prefixes there it is attached under (`paths`, on whole segments; `/` for every path) and the one place the node attaches it (`header` with its `format`, or `bodyField`), with `binding` saying it in one line ("sends OPENAI_API_KEY as the Authorization header (Bearer …) to api.openai.com under /v1/"), its description and whether it is required, and `source`: `app` when the instance has its own value (with its `fingerprint`, the first 16 hex digits of its SHA-256, `setBy` and `setAt`), else `deployment` when the deployment it was created from holds one (`deployment_secret_set`; nothing more of it), else `operator` when the cluster operator's value of it is granted to the instance or its organization and scoped to its package, signer and the binding's host (`ops_secret_set`, `ops_secret_grant`; nothing more of it), else `cluster` (a node's operator value, if it bound one). `managed: true` when a secret of the cluster operator's of that name is scoped to the release's package and signer: then no value of the instance's own or its deployment's is used, `source` is `operator` while the secret is granted to the instance and bound to the binding's host, else `cluster`. Never a value. The owner, or whoever manages the organization's apps.

        **Who:** signed in (a session or an API key).

        Args:
            app: path

        Returns: AppSecrets
        """
        return self._run(_APP_SECRETS, (app,), {}, None)

    def set_egress(self, *, app, egress, confirm=None):
        """Turn one app's egress off or on (`POST /apps/{app}/egress`, `app_set_egress`).

        As `POST /orgs/{org}/egress`, for this instance alone, by its organization's owner or an admin: off, it sends nothing out of the cluster whatever was approved; on again (the consent page only, `kind: setEgress` with `app`) lets it send only while its organization's egress is on too.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            app: path
            egress: body `egress`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: EgressSet
        """
        return self._run(
            _APP_SET_EGRESS, (app,), {}, {"egress": egress}, confirm=confirm
        )

    def storage(self, *, app):
        """What an app stores (`GET /apps/{app}/storage`, `app_storage`).

        Keys, bytes and the bytes of files held, and `lastWriteAt` (Unix seconds of its last committed write, `null` before one).

        **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

        Args:
            app: path

        Returns: AppStorage
        """
        return self._run(_APP_STORAGE, (app,), {}, None)

    def transfer(self, *, app, to, joint_account=UNSET, confirm=None):
        """Hand an app to another account (`POST /apps/{app}/transfer`, `app_transfer`).

        The owner (for an organization's app, while a member and in the app's team), or an organization admin; only to a member of the app's organization (`400 REJECTED` before the passkey is asked for). With `jointAccount`, a member acts for that joint account: the step-up is the member's approval of this exact request, and it goes through once enough members made it (`409 JOINT_APPROVALS_NEEDED` until then). A joint account takes an app only in an organization it owns. Answers `null`.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            app: path
            to: body `to`
            joint_account: body `jointAccount`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: None
        """
        return self._run(
            _APP_TRANSFER,
            (app,),
            {},
            {"to": to, "jointAccount": joint_account},
            confirm=confirm,
        )

    def undelegate(self, *, app, target):
        """Take back what an app may do on another as you (`DELETE /apps/{app}/delegations/{target}`, `app_undelegate`).

        No passkey: it only narrows. `404 NOT_DELEGATED` when you granted nothing there.

        **Who:** signed in (a session or an API key).

        Args:
            app: path
            target: path

        Returns: AppUndelegateResponse200
        """
        return self._run(
            _APP_UNDELEGATE,
            (
                app,
                target,
            ),
            {},
            None,
        )

    def undo(
        self, *, app, without_kept_state=UNSET, use_backup_secrets=UNSET, confirm=None
    ):
        """Undo an app's last upgrade (`POST /apps/{app}/undo`, `app_undo`).

        An owner or admin of the app's organization, within a week of the upgrade (judged on the logged times), with a step-up over `<app> / __undo_upgrade / { apps: { <app>: { to, bundle, from, restorePoint } } }`. The app, and the members its unit's upgrade moved, go back to the release they ran before and, where the upgrade ran on their group, to their restore point's state in a new group (seeded by the node that holds it, as a restore is): the one move to an older release. Whatever they wrote since the restore point is lost to them (`apps[].lostWrites`, as `GET` showed it); their newest state is kept first (`kept`), and where it cannot be, `409 NEWEST_STATE_NOT_KEPT` and nothing is undone, unless `withoutKeptState` gives it up. Each app keeps the secret values it had when the undo started; where its group does not confirm them, `409 PRESENT_SECRETS_UNREACHABLE` and nothing is undone, unless `useBackupSecrets` (in the step-up's arguments too, as `useBackupSecrets: true`, only then) takes the restore point's (only from the cluster version of `presentSecrets` on: `409 FEATURE_NOT_ACTIVE` below it). Answers once each group takes calls again, or after a minute with `restored: false` (calls answer `409 APP_RESTORING` meanwhile; sending the undo again seeds it again), or at once with `overtaken: true` when a later undo or restore gave an app another group. `409 NO_RESTORE_POINT`, `UNDO_WINDOW_PASSED`, `UNDO_STALE` (the app moved on), `UNDO_RELEASE_GONE` (the release it would return to is no longer installed), `UNDO_NOT_AS_NAMED` (a member its unit's run moved: undo its instance), `RESTORE_POINT_UNAVAILABLE` (its node does not answer, is still reading the files after 20 s (it goes on: try again), or found one missing, or the upgrade changed the compute component and kept no file: upgrade the app to another release), each before the step-up. A pinned instance (its record's `lineage`) goes back only to a release of its own package and publisher, an older one included: `409 OUTSIDE_LINEAGE`, before the step-up.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            app: path
            without_kept_state: body `withoutKeptState`
            use_backup_secrets: body `useBackupSecrets`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: UndoDone
        """
        return self._run(
            _APP_UNDO,
            (app,),
            {},
            {
                "withoutKeptState": without_kept_state,
                "useBackupSecrets": use_backup_secrets,
            },
            confirm=confirm,
        )

    def undo_view(self, *, app):
        """The upgrade an app may undo (`GET /apps/{app}/undo`, `app_undo_view`).

        `apps` is the app and at most `MAX_USES` (16) members, so not paged. For whoever may read the app. `available`: whether an owner or admin may undo its last upgrade now (within a week of it, while it runs what the upgrade moved it to, its restore point's node answering, and no check having found a file of it missing); else `reason` says why. It reads no file: each app's `files` says how far the check is that an undo starts, and only `checked` that all are there. `apps`: the app, and the members its unit's upgrade moved with it, each with what the undo may lose: the restore point is the state just before the upgrade, so whatever the app wrote since is gone.

        **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

        Args:
            app: path

        Returns: UndoView
        """
        return self._run(_APP_UNDO_VIEW, (app,), {}, None)

    def unlink(self, *, app, name, confirm=None):
        """Detach an app attached to an app (`DELETE /apps/{app}/links/{name}`, `app_unlink`).

        Whoever manages the app. A member made with the instance is never detached.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            app: path
            name: path
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: AppUnlinkResponse200
        """
        return self._run(
            _APP_UNLINK,
            (
                app,
                name,
            ),
            {},
            {},
            confirm=confirm,
        )

    def update(self, *, app):
        """Whether an update is available for an app (`GET /apps/{app}/update`, `app_update`).

        For whoever may read the app (`GET /apps/{app}`'s rule; a session bound to its package's frontend included), so its frontend can offer the update and open the consent page. `available` carries the update classifier's verdict (`calimero_bundle::update::classify`; absent for an instance on a development bundle), over the whole unit when the instance has members and the caller is a member of its organization or may use every release they move to, as `upgrade-unit` would move them, else the app alone: `class` `red` when the signer changes, egress grows, a state version changes, a member with egress joins or leaves, a release newly calls another app as the person, a release declaring `lineage: pinned` pins an instance that was not, or a release newly declares `files.grants = export` (`reasons` lists each), else `green`; `egress`: the unit's destinations `before` and `after` (empty: no data leaves Calimero; an external endpoint, a TEE included, is a destination like any other), with those `added` and `removed`; `newMethods` and `removedMethods` (a member's as `<path>.<method>`). `available`: for an instance from a deployment, the release the deployment offers for its package, only while that offer serves (someone acting for the deployment's owner may use it), when it is not the one running (`source: deployment`); for any other, the newest release of its package the caller sees, newer than the running one, that the upgrade would take (`source: release`, as a report's `latestReachable`); else `null`. `unit`: whether the instance has apps of its own (`links`), which move with it: review it with `upgradeUnit`. `mayApprove`: whether the caller may approve the upgrade. `approvers`: `owner-and-admins` (the owner and admins of the app's organization), `operator` where the cluster gives it app upgrades. `policy`: the update policy the app follows and its `source`. `available.summary`: the update in one plain line for a banner (the new destinations it adds, else "Nothing changes where your data goes" when green, else its first reason), the same words the consent page and the node's updates page use; the design's `GET /apps/{app}/updates` is this route. `available.approvalsNeeded`: 2 for a red (or unclassified) update where the policy asks for a second approver, else 1; `available.approvedBy`: who approved it first, while that approval waits. `pendingApprovals`: the first approvals waiting for their second that cover this app (its own, or its unit's). `deployment`: the deployment the instance comes from, which chooses its updates, else `null`.

        **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

        Args:
            app: path

        Returns: UpdateView
        """
        return self._run(_APP_UPDATE, (app,), {}, None)

    def upgrade(
        self,
        *,
        app,
        bundle=UNSET,
        package=UNSET,
        version=UNSET,
        service=UNSET,
        migrate=UNSET,
        move_lineage=UNSET,
        without_restore_point=UNSET,
        joint_account=UNSET,
        confirm=None,
    ):
        """Upgrade an app instance (`POST /apps/{app}/upgrade`, `app_upgrade`).

        To a release (`version`, of the app's own package unless `package` names another) or a `bundle`, code only: the state stays and is read by the new code. An owner or admin of the app's organization, whatever the package's manifest declares (`403 FORBIDDEN` for anyone else, before the step-up), with a step-up over `{ bundle, migrate, manifest }`; an upgrade key signs in place of it, and its account is judged the same. Where the release uses (`mode = "create"`) apps the instance lacks, the statement also names them (`adds`: by name, `{ package, version }`), and each is created and linked first, with organization access only, then the app moves. Every one of them, and what each creates in turn, is judged before the step-up (the owner's app quota for all of them, `429 QUOTA_EXCEEDED`; `400 UNIT_TOO_DEEP`; `409 USES_NOT_INSTALLED`; placement). One whose `init` fails is deleted with its link (`422 INIT_FAILED`), the app stays on its release, and a retry creates only those still missing; an upgrade key creates none (`403 FORBIDDEN`), and below cluster version 1.0.2 it is `409 FEATURE_NOT_ACTIVE`, both before the step-up. A refused or failed upgrade leaves the app on its release and answers `422 UPGRADE_FAILED` with the app log's error in `details` (`MigrationsNotSupported` when `migrate` is named: there are no migrations in this version). `error` is the app log's error value (`null` when it ran), free-form: the app's own. An instance created from a deployment moves only to the release its deployment offers for its package (naming no version accepts that offer): another version, another package or a `bundle` is `409 OUTSIDE_DEPLOYMENT`, before the step-up. Where the app's policy asks for a second approver, an update the log cannot classify (a part's release no longer installed) is classified `red` (`unclassified`) and needs the second approver. An instance of a release declaring `lineage: pinned` (its record's `lineage`) moves only to a release of that package, signed by the same publisher: another package or a `bundle` is `409 OUTSIDE_LINEAGE`, an older release `409 LINEAGE_OLDER_RELEASE`, before the step-up. With `moveLineage: true` an owner or admin of the app's organization (never an operator, an upgrade key, an auto-update or a publisher) moves it to a release of another package it may use: the update is red (`movesLineage`), the step-up statement names the target package, version and signer, the pin is re-targeted to it from then on (versions of unrelated packages are not compared), and below cluster version 1.0.2 it is `409 FEATURE_NOT_ACTIVE`. Where the policy asks for a second approver, the first approval names the same package and version (`POST /apps/{app}/upgrade-approvals`). A restore point is taken first, the week's way back (`POST /apps/{app}/undo`); where none can be, `503 RESTORE_POINT_NOT_TAKEN` and nothing ran, unless `withoutRestorePoint` says to go on without one. With `jointAccount`, a member acts for that joint account: the step-up is the member's approval of this exact request, and it goes through once enough members made it (`409 JOINT_APPROVALS_NEEDED` until then).

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            app: path
            bundle: body `bundle`
            package: body `package`
            version: body `version`
            service: body `service`
            migrate: body `migrate`
            move_lineage: body `moveLineage`
            without_restore_point: body `withoutRestorePoint`
            joint_account: body `jointAccount`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: UpgradeApplied
        """
        return self._run(
            _APP_UPGRADE,
            (app,),
            {},
            {
                "bundle": bundle,
                "package": package,
                "version": version,
                "service": service,
                "migrate": migrate,
                "moveLineage": move_lineage,
                "withoutRestorePoint": without_restore_point,
                "jointAccount": joint_account,
            },
            confirm=confirm,
        )

    def upgrade_unit(self, *, app, version, without_restore_point=UNSET, confirm=None):
        """Upgrade an app and the apps it created, in one consent (`POST /apps/{app}/upgrade-unit`, `app_upgrade_unit`).

        An instance with apps of its own (`links`), or whose target release creates some: it moves to `version` of its package, and each member the target release's `uses` gives a release other than the one it runs moves to that release (its lock's, else the newest installed one inside the range), all under one step-up over `{ app, package, version, targets, adds }`. Each member the target release creates that the instance lacks (`adds`) is created and linked first, with organization access only, after every one of them and what each creates in turn was judged before the step-up (the owner's app quota for all of them, `429 QUOTA_EXCEEDED`; `400 UNIT_TOO_DEEP`; placement, `409 RELEASE_DEADLINE`, `409 RUNTIME_TOO_OLD`). One whose `init` fails is deleted with its link (`422 INIT_FAILED`), the instance stays on its release, and a retry creates only those still missing (`409 FEATURE_NOT_ACTIVE` before every node supports it). Answers the run (`GET /orgs/{org}/upgrades/{run}` follows it); each app is upgraded on its own as an organization's run does. `400 NOT_A_UNIT` for an app with no members whose target release creates none. A version the caller may not use answers as one that is not installed, as `POST /apps` installs one (`404 NOT_FOUND`, `400 NO_REGISTRY`), and for an instance from a deployment anything but its offer that still serves `409 OUTSIDE_DEPLOYMENT`, before anything of it is read.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            app: path
            version: body `version`
            without_restore_point: body `withoutRestorePoint`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: UpgradeRunPage
        """
        return self._run(
            _APP_UPGRADE_UNIT,
            (app,),
            {},
            {"version": version, "withoutRestorePoint": without_restore_point},
            confirm=confirm,
        )

    def usage(self, *, app):
        """An app's runs per day (`GET /apps/{app}/usage`, `app_usage`).

        The owner or an organization admin: `today` and the 30 `days` before it, figures as decimal strings; `wallMs` is information only.

        **Who:** signed in (a session or an API key).

        Args:
            app: path

        Returns: AppUsage
        """
        return self._run(_APP_USAGE, (app,), {}, None)

    def view(self, *, app, method, args=UNSET, consistency=UNSET, min_index=UNSET):
        """Read with a view method (`POST /apps/{app}/views`, `views`).

        Read linearizably (`consistency: "strong"`, the default; any value but `"stale"` reads as it): the replica answering waits until it applied the index the app's leader names once it confirmed it leads, and sends the view to the leader if it cannot catch up; or (`"stale"`) on the replica answering, as it stands; `minIndex` waits until the replica applied it (`503 NOT_CAUGHT_UP`). `args`, `result` and each event's `data` are the app's own JSON, free-form here: the app's ABI (`GET /apps/{app}/abi`, or its OpenAPI document) types them. A view that answers a stream of byte parts (`bytes.answer-stream`) is answered not with a `ViewResult` but with `Content-Type: application/vnd.calimero.stream`: a 4-byte big-endian length and that many bytes of JSON record (`{ size, pieces: [{ segment, segmentLen, offset, len }] }`: the total length and each piece's segment hash as stored), then the bytes of the pieces in order, then the 32-byte SHA-256 of those bytes. A client checks each whole segment against its stored hash as it arrives, and the trailer at the end, which alone confirms a ranged piece; a body that ends before the trailer is cut short. A node serves at most 16 streams at once, 4 to one account, 2 to the callers of one app that have no account and 8 to one app (`503 BUSY` past the first, `429 RATE_LIMITED` past a share, with `Retry-After`), sends at most 256 KiB at a time, drops a reader that takes nothing for 30 seconds and cuts a stream that lasts longer than 60 seconds plus its size at 64 KiB a second; an answer whose distinct segments are longer than the bytes it sends plus 64 MiB is `422 STREAM_TOO_SPARSE`; the view's own value is dropped, and the stream goes to whoever the view answered.

        **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

        Args:
            app: path
            method: body `method`
            args: body `args`
            consistency: body `consistency`
            min_index: body `minIndex`

        Returns: ViewResult
        """
        return self._run(
            _VIEWS,
            (app,),
            {},
            {
                "method": method,
                "args": args,
                "consistency": consistency,
                "minIndex": min_index,
            },
        )

    def watch_add(self, *, app, stream, view, args=UNSET, interval_ms=UNSET):
        """Watch a subscribable view (`POST /apps/{app}/watches`, `watch_add`).

        Runs `view` (a view the app's ABI marks `subscribable`) as the caller, with `/views`' gate, records what it read and keeps it on `stream` (a watch stream of `/events?watch=true`): the stream then carries this watch's new answer, `sub`, when an entry that writes what it read (or, for a view that read the directory or the clock, a system change) changes it. `index` is the app's last entry in the state it read and `answer` its answer. The view runs again at most once per the interval its app sets (`watchIntervalMs` in the ABI, default 1000); `intervalMs` can only lengthen it, up to 10000. A stream holds at most 64 watches and a node 2,048; `args` is at most 4 KiB.

        **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

        Args:
            app: path
            stream: body `stream`
            view: body `view`
            args: body `args`
            interval_ms: body `intervalMs`

        Returns: WatchAdded
        """
        return self._run(
            _WATCH_ADD,
            (app,),
            {},
            {"stream": stream, "view": view, "args": args, "intervalMs": interval_ms},
        )

    def watch_remove(self, *, app, sub):
        """Stop watching a view (`DELETE /apps/{app}/watches/{sub}`, `watch_remove`).

        Forgets watch `sub`, which the caller holds.

        **Who:** whoever the app's grants admit (`anyone`: any signed-in account).

        Args:
            app: path
            sub: path

        Returns: WatchRemoveResponse200
        """
        return self._run(
            _WATCH_REMOVE,
            (
                app,
                sub,
            ),
            {},
            None,
        )

    def xcalls(self, *, app, cursor=UNSET, limit=UNSET):
        """An app's cross-app calls (`GET /apps/{app}/xcalls`, `app_xcalls`).

        The owner or an organization admin: how many calls wait in its outbox for delivery (`pending`, a count), and its dead letters, oldest first (`atMs`: the entry time it was dead-lettered at, Unix milliseconds).

        **Who:** signed in (a session or an API key).

        Args:
            app: path
            cursor: query
            limit: query

        Returns: XcallsReport
        """
        return self._run(_APP_XCALLS, (app,), {"cursor": cursor, "limit": limit}, None)


_ACCOUNT_APPS = Operation(
    _account_apps,
    "account_apps",
    body="none",
    answer="json",
)
_ACCOUNT_PROOF_PROVE = Operation(
    _account_proof_prove,
    "account_proof_prove",
    body=AccountProofProveBody,
    answer="json",
    confirm=True,
)
_ACCOUNT_RECOVERY_BEGIN = Operation(
    _account_recovery_begin,
    "account_recovery_begin",
    body=AccountRecoveryBeginBody,
    answer="json",
    once=True,
)
_ACCOUNT_RECOVERY_CANCEL = Operation(
    _account_recovery_cancel,
    "account_recovery_cancel",
    body=ConfirmOnly,
    answer="json",
    confirm=True,
)
_ACCOUNT_RECOVERY_FINISH = Operation(
    _account_recovery_finish,
    "account_recovery_finish",
    body=AccountRecoveryFinishBody,
    answer="json",
    confirm=True,
    once=True,
)
_ACCOUNT_RECOVERY_START = Operation(
    _account_recovery_start,
    "account_recovery_start",
    body=AccountRecoveryStartBody,
    answer="json",
    once=True,
)
_ACTIVITY_LIST = Operation(
    _activity_list,
    "activity_list",
    body="none",
    answer="json",
)
_ALIAS_DELETE = Operation(
    _alias_delete,
    "alias_delete",
    body="none",
    answer="json",
)
_ALIAS_GET = Operation(
    _alias_get,
    "alias_get",
    body="none",
    answer="json",
)
_ALIAS_LIST = Operation(
    _alias_list,
    "alias_list",
    body="none",
    answer="json",
)
_ALIAS_SET = Operation(
    _alias_set,
    "alias_set",
    body=AliasSetBody,
    answer="json",
)
_APIKEY_CREATE = Operation(
    _apikey_create, "apikey_create", body=ApikeyCreateBody, answer="json", confirm=True
)
_APIKEY_LIST = Operation(
    _apikey_list,
    "apikey_list",
    body="none",
    answer="json",
)
_APIKEY_REVOKE = Operation(
    _apikey_revoke, "apikey_revoke", body=ConfirmOnly, answer="json", confirm=True
)
_CHANGE_CANCEL = Operation(
    _change_cancel, "change_cancel", body=ChangeCancelBody, answer="json", confirm=True
)
_CHANGE_FINISH = Operation(
    _change_finish,
    "change_finish",
    body=ChangeFinishBody,
    answer="json",
)
_JOINT_ACCEPT = Operation(
    _joint_accept, "joint_accept", body=ConfirmOnly, answer="json", confirm=True
)
_JOINT_APPROVE = Operation(
    _joint_approve, "joint_approve", body=JointApproveBody, answer="json", confirm=True
)
_JOINT_CREATE = Operation(
    _joint_create, "joint_create", body=JointCreateBody, answer="json", confirm=True
)
_JOINT_LIST = Operation(
    _joint_list,
    "joint_list",
    body="none",
    answer="json",
)
_JOINT_WITHDRAW = Operation(
    _joint_withdraw,
    "joint_withdraw",
    body=JointWithdrawBody,
    answer="json",
    confirm=True,
)
_LOGIN_BEGIN = Operation(
    _login_begin, "login_begin", body=LoginBeginBody, answer="json", once=True
)
_LOGIN_FINISH = Operation(
    _login_finish, "login_finish", body=LoginFinishBody, answer="json", once=True
)
_LOGOUT = Operation(
    _logout,
    "logout",
    body="none",
    answer="json",
)
_LOGOUT_ALL = Operation(
    _logout_all,
    "logout_all",
    body="none",
    answer="json",
)
_ME = Operation(
    _me,
    "me",
    body="none",
    answer="json",
)
_PASSKEY_ADD_BEGIN = Operation(
    _passkey_add_begin,
    "passkey_add_begin",
    body="none",
    answer="json",
)
_PASSKEY_ADD_FINISH = Operation(
    _passkey_add_finish,
    "passkey_add_finish",
    body=PasskeyAddFinishBody,
    answer="json",
    confirm=True,
)
_PASSKEY_LABEL = Operation(
    _passkey_label,
    "passkey_label",
    body=PasskeyLabelBody,
    answer="json",
)
_PASSKEY_REMOVE = Operation(
    _passkey_remove, "passkey_remove", body=ConfirmOnly, answer="json", confirm=True
)
_RECOVERY_CREATE = Operation(
    _recovery_create, "recovery_create", body=ConfirmOnly, answer="json", confirm=True
)
_RECOVERY_REMOVE = Operation(
    _recovery_remove, "recovery_remove", body=ConfirmOnly, answer="json", confirm=True
)
_REFRESH = Operation(
    _refresh,
    "refresh",
    body=RefreshBody,
    answer="json",
)
_REGISTER_BEGIN = Operation(
    _register_begin, "register_begin", body=RegisterBeginBody, answer="json", once=True
)
_REGISTER_FINISH = Operation(
    _register_finish,
    "register_finish",
    body=RegisterFinishBody,
    answer="json",
    confirm=True,
    once=True,
)
_SESSION_REVOKE = Operation(
    _session_revoke,
    "session_revoke",
    body="none",
    answer="json",
)
_SESSIONS_LIST = Operation(
    _sessions_list,
    "sessions_list",
    body="none",
    answer="json",
)
_USAGE = Operation(
    _usage,
    "usage",
    body="none",
    answer="json",
)


class Auth(Group):
    """`client.auth`: the operations core's document groups as `auth`."""

    def account_apps(self, *, cursor=UNSET, limit=UNSET):
        """The account's own apps (`GET /auth/apps`, `account_apps`).

        The apps the account owns, in any organization (a package-bound session: its package's), with its only organization's `approvedReleases`: each app's release, the newer releases it may upgrade to, its last upgrade, its replicas' releases and `lastWriteAt`. On a node without a copy of an organization the listing can trail a membership change by the mirror's lag, and an owner or admin of an organization is judged from root's mirror on every node.

        **Who:** signed in (a session or an API key).

        Args:
            cursor: query
            limit: query

        Returns: AppsReport
        """
        return self._run(_ACCOUNT_APPS, (), {"cursor": cursor, "limit": limit}, None)

    def account_proof_prove(self, *, nonce, audience, org=UNSET, confirm=None):
        """Prove the account to another party (`POST /auth/account-proof`, `account_proof_prove`).

        A statement signed with this node's receipt key that the caller's passkey session asked to bind `nonce` for `audience`. With `org`, the statement also names that organization, signed only for its owner or an admin (a member gets `403`, anyone else `404`) after a fresh passkey assertion (`412` first); without it the statement has no `org`.

        **Who:** a passkey session (an API key is refused). **Step-up:** when the body names `org`, answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            nonce: body `nonce`
            audience: body `audience`
            org: body `org`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: AccountProof
        """
        return self._run(
            _ACCOUNT_PROOF_PROVE,
            (),
            {},
            {"nonce": nonce, "audience": audience, "org": org},
            confirm=confirm,
        )

    def account_recovery_begin(self, *, code):
        """Start an account recovery (`POST /auth/recovery/begin`, `account_recovery_begin`).

        Signed out, with the recovery code: creation options for the passkey that will replace the lost ones. `options` are the WebAuthn options to hand to the browser as they are: free-form here, their shape is WebAuthn's.

        **Who:** anyone.

        Args:
            code: body `code`

        Returns: PasskeyChallenge
        """
        return self._run(_ACCOUNT_RECOVERY_BEGIN, (), {}, {"code": code})

    def account_recovery_cancel(self, *, confirm=None):
        """Cancel an account recovery (`POST /auth/recovery/cancel`, `account_recovery_cancel`).

        With a passkey the account has; `412` first.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: AccountRecoveryCancelResponse200
        """
        return self._run(_ACCOUNT_RECOVERY_CANCEL, (), {}, {}, confirm=confirm)

    def account_recovery_finish(self, *, account_id=UNSET, confirm=None):
        """Finish an account recovery (`POST /auth/recovery/finish`, `account_recovery_finish`).

        Approved by the new passkey once `readyAt` passed (`412` first): adds it and ends every session of the account.

        **Who:** anyone. **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            account_id: body `accountId`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: Session
        """
        return self._run(
            _ACCOUNT_RECOVERY_FINISH, (), {}, {"accountId": account_id}, confirm=confirm
        )

    def account_recovery_start(self, *, challenge_id, code, registration):
        """Spend the recovery code (`POST /auth/recovery/start`, `account_recovery_start`).

        Logs the new passkey as pending; it may finish the recovery once `readyAt` passed (72 h). `401` for a wrong or spent code.

        **Who:** anyone.

        Args:
            challenge_id: body `challengeId`
            code: body `code`
            registration: body `registration`

        Returns: AccountRecoveryPending
        """
        return self._run(
            _ACCOUNT_RECOVERY_START,
            (),
            {},
            {"challengeId": challenge_id, "code": code, "registration": registration},
        )

    def activity_list(self, *, cursor=UNSET, limit=UNSET):
        """What the account's passkeys did (`GET /auth/activity`, `activity_list`).

        Newest first, the last 100: sign-ins (`app`, `origin`), approvals (`method`, `subject`) and, from cluster version 1.0.2, changes to the account's security (passkeys added, changes that wait started, cancelled or applied, recoveries started); there is no email: an account has no contact address, so clients show these. `next` is the `cursor` of the next page.

        **Who:** an account holder (a passkey session not bound to an app's frontend).

        Args:
            cursor: query
            limit: query

        Returns: ActivityList
        """
        return self._run(_ACTIVITY_LIST, (), {"cursor": cursor, "limit": limit}, None)

    def alias_delete(self, *, alias):
        """Remove an alias (`DELETE /auth/aliases/{alias}`, `alias_delete`).

        **Who:** signed in (a session or an API key).

        Args:
            alias: path

        Returns: AliasDeleteResponse200
        """
        return self._run(_ALIAS_DELETE, (alias,), {}, None)

    def alias_get(self, *, alias):
        """Resolve an alias (`GET /auth/aliases/{alias}`, `alias_get`).

        **Who:** signed in (a session or an API key).

        Args:
            alias: path

        Returns: AliasView
        """
        return self._run(_ALIAS_GET, (alias,), {}, None)

    def alias_list(self, *, cursor=UNSET, limit=UNSET):
        """The account's aliases (`GET /auth/aliases`, `alias_list`).

        **Who:** signed in (a session or an API key).

        Args:
            cursor: query
            limit: query

        Returns: AliasList
        """
        return self._run(_ALIAS_LIST, (), {"cursor": cursor, "limit": limit}, None)

    def alias_set(self, *, alias, app):
        """Set an alias (`PUT /auth/aliases/{alias}`, `alias_set`).

        **Who:** signed in (a session or an API key).

        Args:
            alias: path
            app: body `app`

        Returns: AliasSetResponse200
        """
        return self._run(_ALIAS_SET, (alias,), {}, {"app": app})

    def apikey_create(
        self,
        *,
        label=UNSET,
        apps=UNSET,
        package=UNSET,
        org=UNSET,
        methods=UNSET,
        read_only=UNSET,
        allow_confirm=UNSET,
        ttl_secs=UNSET,
        upgrades=UNSET,
        then=UNSET,
        confirm=None,
    ):
        """Make an API key (`POST /auth/apikeys`, `apikey_create`).

        Scoped to `apps` and `methods`, read-only or not, for `ttlSecs`. `package` makes a package key, scoped to an app rather than to some of its instances: it reaches every instance of that package the account reaches, those made later included, and creates more of them (`POST /apps`, unless read-only or scoped to `methods`); with `org`, only in that organization. `package` goes with neither `apps` nor `upgrades`, and `org` only with `package` (`400 BAD_PACKAGE_KEY`); a package the account cannot use and an organization it is not in are `404`; until every node runs a release that keeps the limit it is `409 FEATURE_NOT_ACTIVE`. `upgrades` makes an upgrade key, which signs upgrades of one app in place of a passkey; only an owner or admin of the app's organization makes one (`403 FORBIDDEN`), and its upgrades are judged by that rule again where they apply. `then` (at most 4, 64 KiB as JSON; not with `upgrades`) names confirm call methods of the key's own `apps` that the same passkey approves, each naming the new key: every string argument exactly `key:$key` is written `key:<keyId>` (a follow-up without one is `400 BAD_FOLLOW_UP`), the consent and the system log state each call's arguments only by hash (`argsHash`: SHA-256 of a 16-byte salt, then the arguments as the `412` echoes them, keys sorted by UTF-8 bytes, in compact JSON), the `412` details list them so (`then`), and the retry runs them in order before making the key; the first that fails answers `422 FOLLOW_UP_FAILED` (`details: { index, app, method, error, applied }`) and no key is made. A key write that fails after follow-ups ran adds `applied` and `keyWrite` (`refused`, or `unknown` when it may still land: list the keys and revoke it if unwanted) to its error's `details`. `412` first. The key is shown once.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            label: body `label`
            apps: body `apps`
            package: body `package`
            org: body `org`
            methods: body `methods`
            read_only: body `readOnly`
            allow_confirm: body `allowConfirm`
            ttl_secs: body `ttlSecs`
            upgrades: body `upgrades`
            then: body `then`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: ApiKeyMade
        """
        return self._run(
            _APIKEY_CREATE,
            (),
            {},
            {
                "label": label,
                "apps": apps,
                "package": package,
                "org": org,
                "methods": methods,
                "readOnly": read_only,
                "allowConfirm": allow_confirm,
                "ttlSecs": ttl_secs,
                "upgrades": upgrades,
                "then": then,
            },
            confirm=confirm,
        )

    def apikey_list(self, *, cursor=UNSET, limit=UNSET):
        """The account's API keys (`GET /auth/apikeys`, `apikey_list`).

        **Who:** an account holder (a passkey session not bound to an app's frontend).

        Args:
            cursor: query
            limit: query

        Returns: ApiKeyList
        """
        return self._run(_APIKEY_LIST, (), {"cursor": cursor, "limit": limit}, None)

    def apikey_revoke(self, *, key, confirm=None):
        """Revoke an API key (`DELETE /auth/apikeys/{key}`, `apikey_revoke`).

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            key: path
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: ApikeyRevokeResponse200
        """
        return self._run(_APIKEY_REVOKE, (key,), {}, {}, confirm=confirm)

    def change_cancel(self, *, change, confirm=None):
        """Cancel a change that waits (`POST /auth/changes/cancel`, `change_cancel`).

        With a passkey of the account other than one the change removes; `412` first. `403 PASSKEY_TOO_NEW` for a passkey added within the last 24 hours or after the change started; `409 FEATURE_NOT_ACTIVE` below cluster version 1.0.2.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            change: body `change`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: ChangeCancelResponse200
        """
        return self._run(_CHANGE_CANCEL, (), {}, {"change": change}, confirm=confirm)

    def change_finish(self, *, change):
        """Finish a change that waited (`POST /auth/changes/finish`, `change_finish`).

        Once its `readyAt` passed, with no passkey: the passkey goes with its sessions, or the code is replaced or removed. `409 CHANGE_NOT_READY` (with `details.readyAt`) before then.

        **Who:** an account holder (a passkey session not bound to an app's frontend).

        Args:
            change: body `change`

        Returns: ChangeFinishResponse200
        """
        return self._run(_CHANGE_FINISH, (), {}, {"change": change})

    def joint_accept(self, *, account, confirm=None):
        """Accept a joint account (`POST /joint-accounts/{account}/accept`, `joint_accept`).

        As one of its members, with a passkey over its name, members and threshold (`412` first).

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            account: path
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: JointAcceptResponse200
        """
        return self._run(_JOINT_ACCEPT, (account,), {}, {}, confirm=confirm)

    def joint_approve(self, *, account, action, confirm=None):
        """Approve a waiting action (`POST /joint-accounts/{account}/approve`, `joint_approve`).

        As a member of the joint account, the action `GET /joint-accounts` lists with this `id`: with your passkey (`412` first). It records the approval and carries nothing out: once `needed` is 0, the request that proposed the action goes through when a member sends it again. `404` when the action was done or expired.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            account: path
            action: body `action`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: JointApprovals
        """
        return self._run(
            _JOINT_APPROVE, (account,), {}, {"action": action}, confirm=confirm
        )

    def joint_create(self, *, name, members, threshold=UNSET, confirm=None):
        """Make a joint account (`POST /joint-accounts`, `joint_create`).

        An account 2 to 10 accounts hold together (`members`, you among them), which acts only when `threshold` of them (all when left out, at least 2) approve the same action with their own passkeys. Nobody signs in to it, and its members and threshold never change. It holds and does nothing until every other member accepts it. `412` first. `400 REJECTED` where the operator upgrades the cluster's apps; `409 FEATURE_NOT_ACTIVE` below cluster version 1.0.3.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            name: body `name`
            members: body `members`
            threshold: body `threshold`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: JointAccountMade
        """
        return self._run(
            _JOINT_CREATE,
            (),
            {},
            {"name": name, "members": members, "threshold": threshold},
            confirm=confirm,
        )

    def joint_list(self):
        """Your joint accounts (`GET /joint-accounts`, `joint_list`).

        Each joint account you are a member of: its members and whether each accepted, how many must approve (`threshold`), and the actions waiting on them, with who approved each. An action done or expired may stay listed until the next approval.

        **Who:** an account holder (a passkey session not bound to an app's frontend).

        Returns: JointAccounts
        """
        return self._run(_JOINT_LIST, (), {}, None)

    def joint_withdraw(self, *, account, action, confirm=None):
        """Take back your approval (`POST /joint-accounts/{account}/withdraw`, `joint_withdraw`).

        Of the action `GET /joint-accounts` lists with this `id`, with your passkey (`412` first); an action nobody approves any more disappears. It may not stop one that already has enough approvals. `404` when you have no approval of it.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            account: path
            action: body `action`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: JointWithdrawResponse200
        """
        return self._run(
            _JOINT_WITHDRAW, (account,), {}, {"action": action}, confirm=confirm
        )

    def login_begin(self, *, origin=UNSET, holder_key=UNSET, opens=UNSET, then=UNSET):
        """Start a sign-in (`POST /auth/passkey/login/begin`, `login_begin`).

        A WebAuthn challenge for any passkey of the cluster. `origin` is an app frontend's registered origin, whose rp-id the ceremony then uses. `holderKey` (base64url of an uncompressed P-256 public point, a browser's non-extractable key) binds the session to that key: the challenge states it, its refresh token is used only with the key's `holderProof` and lives 7 days rather than 30. `opens` (with `holderKey` only, at most 32) names the packages that session may open in the same browser without the passkey again (`POST /account/requests/{request}/open`): the challenge states them. `then` names outbound approvals the same passkey makes with the sign-in (in `org`, or in a new organization `newOrg` the sign-in creates): the challenge states them, the ceremony asks for a verified user, and each runs once the session opens. `options` are the WebAuthn options to hand to the browser as they are: free-form here, their shape is WebAuthn's.

        **Who:** anyone.

        Args:
            origin: body `origin`
            holder_key: body `holderKey`
            opens: body `opens`
            then: body `then`

        Returns: PasskeyChallenge
        """
        return self._run(
            _LOGIN_BEGIN,
            (),
            {},
            {"origin": origin, "holderKey": holder_key, "opens": opens, "then": then},
        )

    def login_finish(self, *, challenge_id, assertion):
        """Finish a sign-in (`POST /auth/passkey/login/finish`, `login_finish`).

        **Who:** anyone.

        Args:
            challenge_id: body `challengeId`
            assertion: body `assertion`

        Returns: Session
        """
        return self._run(
            _LOGIN_FINISH, (), {}, {"challengeId": challenge_id, "assertion": assertion}
        )

    def logout(self):
        """End this session (`POST /auth/logout`, `logout`).

        **Who:** a passkey session (an API key is refused).

        Returns: LogoutResponse200
        """
        return self._run(_LOGOUT, (), {}, None)

    def logout_all(self):
        """End every session of the account (`POST /auth/logout-all`, `logout_all`).

        `revoked`: how many sessions ended.

        **Who:** an account holder (a passkey session not bound to an app's frontend).

        Returns: SessionsRevoked
        """
        return self._run(_LOGOUT_ALL, (), {}, None)

    def me(self):
        """The caller's account (`GET /auth/me`, `me`).

        The account, its passkeys (with `addedAt` and `lastSignInAt`), organizations (a sign-up makes none; `personal` is always false, kept for older clients), recovery state, and how the caller came (`via`). A session opened on an instance's own site reads the account's id and name and that instance's organization alone: `passkeys` empty, no recovery state. An API key scoped to `methods` reads only the account's id and name. The listing is read from root's mirror of each organization on every node, one that holds a copy included, so it can trail a membership change by the mirror's lag.

        **Who:** signed in (a session or an API key).

        Returns: AccountView
        """
        return self._run(_ME, (), {}, None)

    def passkey_add_begin(self):
        """Start adding a passkey (`POST /auth/passkeys/add/begin`, `passkey_add_begin`).

        Creation options for another passkey (a device) on the caller's account. `options` are the WebAuthn options to hand to the browser as they are: free-form here, their shape is WebAuthn's.

        **Who:** an account holder (a passkey session not bound to an app's frontend).

        Returns: PasskeyChallenge
        """
        return self._run(_PASSKEY_ADD_BEGIN, (), {}, None)

    def passkey_add_finish(self, *, challenge_id, registration, confirm=None):
        """Finish adding a passkey (`POST /auth/passkeys/add/finish`, `passkey_add_finish`).

        Answers `412` first; sent again with `confirm` signed by a passkey the account already has.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            challenge_id: body `challengeId`
            registration: body `registration`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: PasskeyAdded
        """
        return self._run(
            _PASSKEY_ADD_FINISH,
            (),
            {},
            {"challengeId": challenge_id, "registration": registration},
            confirm=confirm,
        )

    def passkey_label(self, *, cred, label):
        """Name a passkey (`POST /auth/passkeys/{cred}`, `passkey_label`).

        **Who:** an account holder (a passkey session not bound to an app's frontend).

        Args:
            cred: path
            label: body `label`

        Returns: PasskeyLabelResponse200
        """
        return self._run(_PASSKEY_LABEL, (cred,), {}, {"label": label})

    def passkey_remove(self, *, cred, confirm=None):
        """Remove a passkey (`DELETE /auth/passkeys/{cred}`, `passkey_remove`).

        Its sessions end. `412` first; the retry's JSON body is `{ confirm }`. From cluster version 1.0.2 the removal waits 24 hours (`pending`), unless a passkey added earlier removes one added within the last 24 hours, which goes at once (`{}`); `409 CHANGE_PENDING` while its removal is under way.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            cred: path
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: ChangeStarted
        """
        return self._run(_PASSKEY_REMOVE, (cred,), {}, {}, confirm=confirm)

    def recovery_create(self, *, confirm=None):
        """Make a recovery code (`POST /auth/recovery`, `recovery_create`).

        Shown once, replacing any; `412` first. From cluster version 1.0.2 replacing a code waits 24 hours (`pending`); `409 CHANGE_PENDING` while a code change is under way.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: RecoveryCode
        """
        return self._run(_RECOVERY_CREATE, (), {}, {}, confirm=confirm)

    def recovery_remove(self, *, confirm=None):
        """Remove the recovery code (`DELETE /auth/recovery`, `recovery_remove`).

        From cluster version 1.0.2 it waits 24 hours (`pending`); `409 CHANGE_PENDING` while a code change is under way.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: ChangeStarted
        """
        return self._run(_RECOVERY_REMOVE, (), {}, {}, confirm=confirm)

    def refresh(self, *, refresh_token, holder_proof=UNSET, opens=UNSET):
        """Refresh a session (`POST /auth/refresh`, `refresh`).

        A new session and the refresh token to use next (the same one until it is an hour old). A reused, superseded token ends the sessions it opened. A token bound to a holder key needs `holderProof`: `signature` (base64url, the 64-byte `r ‖ s` of ECDSA P-256 with SHA-256) by that key over `"calimero.refresh-holder.v1\\0" ‖ b64url(SHA-256(refreshToken)) ‖ "\\0" ‖ at ‖ "\\0"`, `at` being Unix seconds within 120 of the node's clock; `401 HOLDER_PROOF_REQUIRED` without it, `401 BAD_HOLDER_PROOF` when it does not verify. Neither spends the token. A superseded token bound to a holder key ends its sessions only with that key's `holderProof` for it, so a copy without one is refused the same way and ends nothing. `opens` keeps only the packages it names of those the session may open (`login/begin { opens }`), for good; absent, all of them.

        **Who:** anyone.

        Args:
            refresh_token: body `refreshToken`
            holder_proof: body `holderProof`
            opens: body `opens`

        Returns: Session
        """
        return self._run(
            _REFRESH,
            (),
            {},
            {
                "refreshToken": refresh_token,
                "holderProof": holder_proof,
                "opens": opens,
            },
        )

    def register_begin(
        self, *, name=UNSET, origin=UNSET, invite=UNSET, deployment=UNSET
    ):
        """Start a sign-up (`POST /auth/passkey/register/begin`, `register_begin`).

        Creation options for a new passkey. `invite` is an organization or cluster sign-up invite token, which the policy may require; `deployment` the deployment the person signs up through (a frontend on its host names it), whose sign-up setting is judged too unless `invite` admits it (an invite admits on its own and is not counted against the deployment): `403 SIGN_UP_REFUSED` for one that takes no new accounts, does not exist or, under the `deployments` policy, never set its sign-up, `429 QUOTA_EXCEEDED` past its allowance this minute or its total, `409 FEATURE_NOT_ACTIVE` below the cluster version that brings it. `403 SIGN_UP_REFUSED` when the policy would refuse the sign-up (`deployments` without a deployment or an invite); `429 RATE_LIMITED`, with `Retry-After`, while this node has taken as many sign-ups as it takes per minute (the retry of `register/finish` spends one, invited or not). `options` are the WebAuthn options to hand to the browser as they are: free-form here, their shape is WebAuthn's.

        **Who:** anyone.

        Args:
            name: body `name`
            origin: body `origin`
            invite: body `invite`
            deployment: body `deployment`

        Returns: PasskeyChallenge
        """
        return self._run(
            _REGISTER_BEGIN,
            (),
            {},
            {
                "name": name,
                "origin": origin,
                "invite": invite,
                "deployment": deployment,
            },
        )

    def register_finish(
        self,
        *,
        challenge_id,
        registration,
        invite=UNSET,
        deployment=UNSET,
        holder_key=UNSET,
        confirm=None,
    ):
        """Finish a sign-up (`POST /auth/passkey/register/finish`, `register_finish`).

        The new passkey's registration. Answers `412 CONFIRM_REQUIRED` first: the new passkey signs the account it creates, the `deployment` it is created through among it; the retry with `confirm` (and the same `invite` and `deployment`: `400 WRONG_DEPLOYMENT` for another) opens a session, and redeems `invite` for the new account. The deployment's sign-up setting is judged on both halves, as on `register/begin`, and again where the account applies, which records the deployment. `holderKey` on the first finish binds that session to a device key, as on `/auth/passkey/login/begin`.

        **Who:** anyone. **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            challenge_id: body `challengeId`
            registration: body `registration`
            invite: body `invite`
            deployment: body `deployment`
            holder_key: body `holderKey`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: Session
        """
        return self._run(
            _REGISTER_FINISH,
            (),
            {},
            {
                "challengeId": challenge_id,
                "registration": registration,
                "invite": invite,
                "deployment": deployment,
                "holderKey": holder_key,
            },
            confirm=confirm,
        )

    def session_revoke(self, *, session):
        """End one session (`DELETE /auth/sessions/{session}`, `session_revoke`).

        `404` for a session the account does not hold live.

        **Who:** an account holder (a passkey session not bound to an app's frontend).

        Args:
            session: path

        Returns: SessionRevokeResponse200
        """
        return self._run(_SESSION_REVOKE, (session,), {}, None)

    def sessions_list(self, *, cursor=UNSET, limit=UNSET):
        """The account's live sessions (`GET /auth/sessions`, `sessions_list`).

        Latest active first, at most 256. `openedAt` (Unix seconds) is `null` for a session opened before the node kept it.

        **Who:** an account holder (a passkey session not bound to an app's frontend).

        Args:
            cursor: query
            limit: query

        Returns: SessionList
        """
        return self._run(_SESSIONS_LIST, (), {"cursor": cursor, "limit": limit}, None)

    def usage(self):
        """The account's usage against its quotas (`GET /auth/usage`, `usage`).

        The apps the account owns, its bundle bytes (a decimal string), API keys and owned organizations; the file bytes held by each payer it belongs to (each organization it is in, and `account:<id>` for its own apps); the cluster's quotas; and what today's runs of the apps the account develops used (decimal strings).

        **Who:** signed in (a session or an API key).

        Returns: AccountUsage
        """
        return self._run(_USAGE, (), {}, None)


_CONSENT_PAGE_CREATE = Operation(
    _consent_page_create,
    "consent_page_create",
    body=(
        ConsentPageCreateBodyType0,
        ConsentPageCreateBodyType1,
        ConsentPageCreateBodyType10,
        ConsentPageCreateBodyType11,
        ConsentPageCreateBodyType12,
        ConsentPageCreateBodyType13,
        ConsentPageCreateBodyType14,
        ConsentPageCreateBodyType15,
        ConsentPageCreateBodyType16,
        ConsentPageCreateBodyType17,
        ConsentPageCreateBodyType18,
        ConsentPageCreateBodyType19,
        ConsentPageCreateBodyType2,
        ConsentPageCreateBodyType20,
        ConsentPageCreateBodyType21,
        ConsentPageCreateBodyType22,
        ConsentPageCreateBodyType23,
        ConsentPageCreateBodyType24,
        ConsentPageCreateBodyType25,
        ConsentPageCreateBodyType3,
        ConsentPageCreateBodyType4,
        ConsentPageCreateBodyType5,
        ConsentPageCreateBodyType6,
        ConsentPageCreateBodyType7,
        ConsentPageCreateBodyType8,
        ConsentPageCreateBodyType9,
    ),
    answer="json",
)
_CONSENT_PAGE_RESULT = Operation(
    _consent_page_result,
    "consent_page_result",
    body="none",
    answer="json",
)


class Consent(Group):
    """`client.consent`: the operations core's document groups as `consent`."""

    def page_create(self, *, body):
        """Ask the account's owner to approve (`POST /consent/requests`, `consent_page_create`).

        From an app's frontend: an instance of a release or a deployment's offer (`install`: the install sheet, what gets created, where data can go and that updates wait for an approval; `outcome` names the `appId` and its `links`), an update policy (`updatePolicy`, an owner or admin of the organization), the node's updates page (`updates`, at `/updates/{request}`: the person unlocks it with their passkey, then it lists the updates waiting across the apps they approve and their organizations' policies), a release approval, an upgrade of its instance, outbound prefixes, a new organization, a new invite or joining with one, leaving an organization, a member's removal, role, teams or capabilities, an invite's revocation, an organization's name, its deletion, apps added to it (`addApps`, an admin's, of any packages the person may use, for an organization that has app teams: one approval gives each package its app team), defaults or all-apps grants, approved on the node's own consent page (`url`), which takes the passkey. What the approval made (`orgId`, an invite's `token`, the `org` joined, a rename's `{ orgId, name }`, a deletion's `apps`) is in `/consent/{request}/result`'s `outcome`. 64 KiB at most. The node's updates page reads root's mirror of each organization on every node, one that holds a copy included, so it can trail a membership change by the mirror's lag.

        **Who:** a passkey session (an API key is refused).

        Args:
            body: the body, one of ConsentPageCreateBodyType0, ConsentPageCreateBodyType1, ConsentPageCreateBodyType10, ConsentPageCreateBodyType11, ConsentPageCreateBodyType12, ConsentPageCreateBodyType13, ConsentPageCreateBodyType14, ConsentPageCreateBodyType15, ConsentPageCreateBodyType16, ConsentPageCreateBodyType17, ConsentPageCreateBodyType18, ConsentPageCreateBodyType19, ConsentPageCreateBodyType2, ConsentPageCreateBodyType20, ConsentPageCreateBodyType21, ConsentPageCreateBodyType22, ConsentPageCreateBodyType23, ConsentPageCreateBodyType24, ConsentPageCreateBodyType25, ConsentPageCreateBodyType3, ConsentPageCreateBodyType4, ConsentPageCreateBodyType5, ConsentPageCreateBodyType6, ConsentPageCreateBodyType7, ConsentPageCreateBodyType8, ConsentPageCreateBodyType9

        Returns: ConsentRequestMade
        """
        return self._run(_CONSENT_PAGE_CREATE, (), {}, body)

    def page_result(self, *, request):
        """What became of a consent request (`GET /consent/{request}/result`, `consent_page_result`).

        `decidedAt` (Unix seconds) is `null` while it is pending. `outcome`, once approved, is what the approval made: `{ orgId }` for `createOrg` (with `teamId`, the asking app's own team the organization starts with, when an app's frontend asked on a cluster that makes it), `{ token }` for `createInvite`, `{ org }` for `acceptInvite`, `{ orgId, name }` for `renameOrg`, `{ apps }` (the apps deleted) for `deleteOrg`, `{ mode, teams }` (what `POST /orgs/{org}/app-teams` answers) for `addApps`; absent for the other kinds.

        **Who:** a passkey session (an API key is refused).

        Args:
            request: path

        Returns: ConsentResult
        """
        return self._run(_CONSENT_PAGE_RESULT, (request,), {}, None)


_ACCOUNT_PAGE_CREATE = Operation(
    _account_page_create,
    "account_page_create",
    body=AccountPageCreateBody,
    answer="json",
)
_ACCOUNT_PAGE_OPEN_APP = Operation(
    _account_page_open_app,
    "account_page_open_app",
    body=AccountPageOpenAppBody,
    answer="json",
)
_DEPLOYMENT_CREATE = Operation(
    _deployment_create,
    "deployment_create",
    body=DeploymentBody,
    answer="json",
    confirm=True,
)
_DEPLOYMENT_DELETE = Operation(
    _deployment_delete,
    "deployment_delete",
    body=ConfirmOnly,
    answer="json",
    confirm=True,
)
_DEPLOYER_GRANT = Operation(
    _deployer_grant, "deployer_grant", body=DeployerBody, answer="json", confirm=True
)
_DEPLOYER_LIST = Operation(
    _deployer_list,
    "deployer_list",
    body="none",
    answer="json",
)
_DEPLOYER_REVOKE = Operation(
    _deployer_revoke, "deployer_revoke", body=ConfirmOnly, answer="json", confirm=True
)
_DEPLOYMENT_GATE_SET = Operation(
    _deployment_gate_set,
    "deployment_gate_set",
    body=DeploymentGateBody,
    answer="json",
    confirm=True,
)
_DEPLOYMENT_GET = Operation(
    _deployment_get,
    "deployment_get",
    body="none",
    answer="json",
)
_DEPLOYMENT_LIST = Operation(
    _deployment_list,
    "deployment_list",
    body="none",
    answer="json",
)
_DEPLOYMENT_OFFER = Operation(
    _deployment_offer, "deployment_offer", body=OfferBody, answer="json", confirm=True
)
_DEPLOYMENT_ORGS = Operation(
    _deployment_orgs,
    "deployment_orgs",
    body="none",
    answer="json",
)
_DEPLOYMENT_SECRET_CLEAR = Operation(
    _deployment_secret_clear,
    "deployment_secret_clear",
    body=ConfirmOnly,
    answer="json",
    confirm=True,
)
_DEPLOYMENT_SECRET_SET = Operation(
    _deployment_secret_set,
    "deployment_secret_set",
    body=DeploymentSecretBody,
    answer="json",
    confirm=True,
)
_DEPLOYMENT_SECRETS = Operation(
    _deployment_secrets,
    "deployment_secrets",
    body="none",
    answer="json",
)
_SIGN_UP_INVITE_CREATE = Operation(
    _sign_up_invite_create,
    "sign_up_invite_create",
    body=SignUpInviteCreateBody,
    answer="json",
    confirm=True,
)
_SIGN_UP_INVITE_LIST = Operation(
    _sign_up_invite_list,
    "sign_up_invite_list",
    body="none",
    answer="json",
)
_SIGN_UP_INVITE_REVOKE = Operation(
    _sign_up_invite_revoke,
    "sign_up_invite_revoke",
    body=ConfirmOnly,
    answer="json",
    confirm=True,
)
_SIGN_UP_PUBLIC = Operation(
    _sign_up_public,
    "sign_up_public",
    body="none",
    answer="json",
)
_SIGN_UP_SET = Operation(
    _sign_up_set, "sign_up_set", body=SignUpSetBody, answer="json", confirm=True
)
_DEPLOYMENT_SIGN_UP_SETTING_SET = Operation(
    _deployment_sign_up_setting_set,
    "deployment_sign_up_setting_set",
    body=DeploymentSignUpBody,
    answer="json",
    confirm=True,
)
_DEPLOYMENT_TRANSFER_ACCEPT = Operation(
    _deployment_transfer_accept,
    "deployment_transfer_accept",
    body=DeploymentTransferAcceptBody,
    answer="json",
    confirm=True,
)
_DEPLOYMENT_TRANSFER_CANCEL = Operation(
    _deployment_transfer_cancel,
    "deployment_transfer_cancel",
    body=ConfirmOnly,
    answer="json",
    confirm=True,
)
_DEPLOYMENT_TRANSFER_OFFER = Operation(
    _deployment_transfer_offer,
    "deployment_transfer_offer",
    body=DeploymentTransferOfferBody,
    answer="json",
    confirm=True,
)
_DEPLOYMENT_WITHDRAW = Operation(
    _deployment_withdraw,
    "deployment_withdraw",
    body=ConfirmOnly,
    answer="json",
    confirm=True,
)


class Deployments(Group):
    """`client.deployments`: the operations core's document groups as `deployments`."""

    def account_page_create(
        self,
        *,
        package,
        return_to,
        holder_key,
        seal_key,
        mode,
        invite=UNSET,
        name=UNSET,
        deployment=UNSET,
        opens=UNSET,
    ):
        """Send a person to the account page (`POST /account/requests`, `account_page_create`).

        An app's page, with no session, asks the node to sign its user up (`signUp`) or in (`signIn`) on the node's own account page (`url`, at `/account/{request}`), where the passkey is made or used under the cluster's rp-id and held to no site, so it also approves on the consent page. `returnTo` must be an origin the cluster serves `package` on (its package or deployment host, a served custom domain) or one registered for it: no other site collects the session, an origin its manifest merely names included (`400 RETURN_TO_NOT_ALLOWED`). `holderKey` (base64url of an uncompressed P-256 point, the app's non-extractable key) binds the session the page opens, which is bound to `package` (and to `returnTo`'s origin when it is a registered one), as a sign-in on the app's own page is. `sealKey` (the same shape, a one-time key) is what the page seals the answer to: it sends the person to `returnTo#state={requestId}&box={sealed}`, where `sealed` is `base64url(epk ‖ iv ‖ ciphertext)` of `{ v: 1, accountId, sessionToken, expiresAt, refreshToken, nodeUrl, nodes, package, mode }`, ECDH P-256, HKDF-SHA256 (empty salt, info `calimero.account-page.v1`), AES-256-GCM with the request id as additional data; a cancel sends `returnTo#state={requestId}&cancelled=1`. A sign-up is judged by the cluster's sign-up policy (with `invite`) and this node's pace of sign-ups first (`403 SIGN_UP_REFUSED`, `429 RATE_LIMITED`); `name` is the account's name the page starts with. `deployment` is the deployment the page comes through: on a deployment's host, that deployment (one named must be it); elsewhere one that offers `package` (`400 DEPLOYMENT_NOT_FOR_PACKAGE`). `opens` names the packages the session may open, as on `login/begin`. The request lives 10 minutes in this node's memory and is used once. 64 KiB at most.

        **Who:** anyone.

        Args:
            package: body `package`
            return_to: body `returnTo`
            holder_key: body `holderKey`
            seal_key: body `sealKey`
            mode: body `mode`
            invite: body `invite`
            name: body `name`
            deployment: body `deployment`
            opens: body `opens`

        Returns: AccountRequestMade
        """
        return self._run(
            _ACCOUNT_PAGE_CREATE,
            (),
            {},
            {
                "package": package,
                "returnTo": return_to,
                "holderKey": holder_key,
                "sealKey": seal_key,
                "mode": mode,
                "invite": invite,
                "name": name,
                "deployment": deployment,
                "opens": opens,
            },
        )

    def account_page_open_app(self, *, request, refresh_token, holder_proof=UNSET):
        """Open an app from a session that may (`POST /account/requests/{request}/open`, `account_page_open_app`).

        Signs the person in to the app of a `signIn` account request with no page and no passkey, for a session whose passkey approved it (`login/begin { opens }`): `refreshToken` is that session's, with its `holderProof` as on `/auth/refresh`, and it is not spent (a superseded one is `401`: refresh first). Answers `redirect`, the request's `returnTo` with the app's session sealed to the app's `sealKey` in its fragment, as the account page answers, so whoever made the request reads that. The app's session is bound to its package and its own holder key and belongs to the same browser session: signing out, or removing the passkey, ends both. `403 APP_NOT_APPROVED`: the passkey did not approve the package, another publisher signs it, or the passkey was made for another site; the app then signs in itself. Any node takes it. The request is used up unless this refuses the session first, or it names no sign-in request.

        **Who:** anyone.

        Args:
            request: path
            refresh_token: body `refreshToken`
            holder_proof: body `holderProof`

        Returns: AccountRequestOpened
        """
        return self._run(
            _ACCOUNT_PAGE_OPEN_APP,
            (request,),
            {},
            {"refreshToken": refresh_token, "holderProof": holder_proof},
        )

    def create(self, *, name, owner, confirm=None):
        """Create a deployment (`POST /deployments`, `deployment_create`).

        A named set of releases an owner (an account or organization) offers for others to instantiate. Answers its id, the record as made (no apps yet) and its frontend host (`null` on a node with no apps domain). An organization owns a deployment only holding a recovery key (`POST /orgs/{org}/recovery`), so a lost passkey never locks it: `409 RECOVERY_KEY_REQUIRED` before the step-up.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            name: body `name`
            owner: body `owner`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: DeploymentCreated
        """
        return self._run(
            _DEPLOYMENT_CREATE, (), {}, {"name": name, "owner": owner}, confirm=confirm
        )

    def delete(self, *, id, confirm=None):
        """Delete a deployment (`DELETE /deployments/{id}`, `deployment_delete`).

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            id: path
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: DeploymentDeleted
        """
        return self._run(_DEPLOYMENT_DELETE, (id,), {}, {}, confirm=confirm)

    def deployer_grant(self, *, deployer, until=UNSET, confirm=None):
        """Grant a deployer (`POST /deployers`, `deployer_grant`).

        The cluster's owner, with a passkey.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            deployer: body `deployer`
            until: body `until`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: DeployerGranted
        """
        return self._run(
            _DEPLOYER_GRANT,
            (),
            {},
            {"deployer": deployer, "until": until},
            confirm=confirm,
        )

    def deployer_list(self, *, cursor=UNSET, limit=UNSET):
        """The deployers (`GET /deployers`, `deployer_list`).

        The operator, or the cluster's owner: the deployments and deployers governance, the owner (`null` until named), and every grant (`until` RFC 3339 and `untilSecs`, `null` for none; `grantedAt` RFC 3339; `deployer` `null` for a key it cannot read).

        **Who:** an account holder (a passkey session not bound to an app's frontend).

        Args:
            cursor: query
            limit: query

        Returns: DeployerList
        """
        return self._run(_DEPLOYER_LIST, (), {"cursor": cursor, "limit": limit}, None)

    def deployer_revoke(self, *, key, confirm=None):
        """Revoke a deployer (`DELETE /deployers/{key}`, `deployer_revoke`).

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            key: path
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: DeployerRevoked
        """
        return self._run(_DEPLOYER_REVOKE, (key,), {}, {}, confirm=confirm)

    def gate_set(self, *, id, gate=UNSET, confirm=None):
        """Name a deployment's sign-up gate (`PUT /deployments/{id}/gate`, `deployment_gate_set`).

        A sign-up through the deployment on the node's account page goes to the gate first, before any passkey is made: the page sends the person to `url` with `request`, `deployment` and `return` (the page) added, and goes on only with the gate's Ed25519 signature over `calimero.admission.v1\\0 || deployment || 0 || request || 0 || expiresAt` (decimal Unix seconds, at most 15 minutes ahead), checked against `key`. `gate: null` drops it. A manager, with a step-up over `deployment:{id} / __set_gate / { gate }`; `400 REJECTED` for a URL that is not https (http on a localhost name), carries a fragment or is past 512 bytes, or a key that is not 32 bytes; `404` dropping a gate the deployment does not name.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            id: path
            gate: body `gate`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: DeploymentGateSet
        """
        return self._run(
            _DEPLOYMENT_GATE_SET, (id,), {}, {"gate": gate}, confirm=confirm
        )

    def get(self, *, id):
        """One deployment (`GET /deployments/{id}`, `deployment_get`).

        As anyone may read it: its name, its owner's kind and name (`null` when unknown), and the releases it offers (at most `MAX_APPS_PER_DEPLOYMENT`, 64, so not paged); never its managers or customers.

        **Who:** signed in (a session or an API key).

        Args:
            id: path

        Returns: PublicDeployment
        """
        return self._run(_DEPLOYMENT_GET, (id,), {}, None)

    def list(self, *, cursor=UNSET, limit=UNSET):
        """Deployments (`GET /deployments`, `deployment_list`).

        The deployments the caller manages, and in `offered` those offered to an owner it acts for, waiting for its acceptance (`POST /deployments/{id}/transfer/accept`).

        **Who:** signed in (a session or an API key).

        Args:
            cursor: query
            limit: query

        Returns: DeploymentList
        """
        return self._run(_DEPLOYMENT_LIST, (), {"cursor": cursor, "limit": limit}, None)

    def offer(self, *, id, app, package, version, confirm=None):
        """Offer a release in a deployment (`POST /deployments/{id}/apps`, `deployment_offer`).

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            id: path
            app: body `app`
            package: body `package`
            version: body `version`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: AppOffered
        """
        return self._run(
            _DEPLOYMENT_OFFER,
            (id,),
            {},
            {"app": app, "package": package, "version": version},
            confirm=confirm,
        )

    def orgs(self, *, id, cursor=UNSET, limit=UNSET):
        """The organizations a deployment serves (`GET /deployments/{id}/orgs`, `deployment_orgs`).

        For its managers: each organization with instances from it, its name (`null` when unknown), member counts (`activeMembers30d`: active in the last 30 days), its instances and the releases they run, and when its first was created (RFC 3339); instances outside an organization are only counted (`outsideOrgs`). Never who the members are.

        **Who:** signed in (a session or an API key).

        Args:
            id: path
            cursor: query
            limit: query

        Returns: DeploymentOrgs
        """
        return self._run(
            _DEPLOYMENT_ORGS, (id,), {"cursor": cursor, "limit": limit}, None
        )

    def secret_clear(self, *, id, name, confirm=None):
        """Remove a deployment's value of a secret (`DELETE /deployments/{id}/secrets/{name}`, `deployment_secret_clear`).

        Its instances that set no value of their own fall back to the operator's. A manager, with a step-up over `deployment:{id} / __clear_secret / { name }`; `404` when the deployment holds no value of it.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            id: path
            name: path
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: DeploymentSecretCleared
        """
        return self._run(
            _DEPLOYMENT_SECRET_CLEAR,
            (
                id,
                name,
            ),
            {},
            {},
            confirm=confirm,
        )

    def secret_set(self, *, id, name, value, confirm=None):
        """Set a deployment's value of a secret (`PUT /deployments/{id}/secrets/{name}`, `deployment_secret_set`).

        Every instance created from the deployment uses it unless the instance set its own (`app_secret_set`), and only where the secret's binding says (its host, header or body field), for an instance whose release declares the name; it wins over a node's operator value, and is not used for a release a secret of the cluster operator's of that name covers (`managed` in `app_secrets`). Kept in the system group's state, sealed, never shown again (`deployment_secrets` answers its fingerprint) and out of every app's reach. A manager of the deployment, with a step-up over `deployment:{id} / __set_secret / { name, fingerprint }`: the value is never in the consent. `404 UNDECLARED_SECRET` unless a release the deployment offers declares the name, or a release one of those references in its signed `uses` (an installed release of the package inside the reference's range), whose value reaches the apps an instance creates with it; a name of A-Z, 0-9 and `_` and a value of 1 to 4,096 bytes (`400 BAD_SECRET`); at most 16 per deployment (`429 QUOTA_EXCEEDED`);

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            id: path
            name: path
            value: body `value`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: DeploymentSecretSet
        """
        return self._run(
            _DEPLOYMENT_SECRET_SET,
            (
                id,
                name,
            ),
            {},
            {"value": value},
            confirm=confirm,
        )

    def secrets(self, *, id):
        """A deployment's secrets (`GET /deployments/{id}/secrets`, `deployment_secrets`).

        At most `MAX_APPS_PER_DEPLOYMENT` (64) apps times the secrets a release declares (`MAX_SECRETS`, 16) rows, so not paged. For its managers, on fresh state: every secret a release the deployment offers declares, or a release one of those references (`uses`, for the apps it creates), and every one it holds a value of. Each row names the deployment's apps whose release declares it or references one that does (`apps`, empty when none does any more: the value is kept, unused, until cleared), the releases that declare it (`declaredBy`) and `set`; a set one adds its `fingerprint` (the first 16 hex digits of the value's SHA-256), `setBy` (`account:<id>`) and `setAt` (Unix seconds). Never a value.

        **Who:** signed in (a session or an API key).

        Args:
            id: path

        Returns: DeploymentSecrets
        """
        return self._run(_DEPLOYMENT_SECRETS, (id,), {}, None)

    def sign_up_invite_create(self, *, uses=UNSET, ttl_secs=UNSET, confirm=None):
        """Issue a cluster sign-up invite (`POST /sign-up/invites`, `sign_up_invite_create`).

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            uses: body `uses`
            ttl_secs: body `ttlSecs`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: SignUpInviteMade
        """
        return self._run(
            _SIGN_UP_INVITE_CREATE,
            (),
            {},
            {"uses": uses, "ttlSecs": ttl_secs},
            confirm=confirm,
        )

    def sign_up_invite_list(self, *, cursor=UNSET, limit=UNSET):
        """Cluster sign-up invites (`GET /sign-up/invites`, `sign_up_invite_list`).

        **Who:** an account holder (a passkey session not bound to an app's frontend).

        Args:
            cursor: query
            limit: query

        Returns: SignUpInviteList
        """
        return self._run(
            _SIGN_UP_INVITE_LIST, (), {"cursor": cursor, "limit": limit}, None
        )

    def sign_up_invite_revoke(self, *, key, confirm=None):
        """Withdraw a cluster sign-up invite (`DELETE /sign-up/invites/{key}`, `sign_up_invite_revoke`).

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            key: path
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: InviteKey
        """
        return self._run(_SIGN_UP_INVITE_REVOKE, (key,), {}, {}, confirm=confirm)

    def sign_up_public(self):
        """The sign-up policy (`GET /sign-up`, `sign_up_public`).

        Who may create an account here, the cluster's name and the tag a sign-in uses to pick the person's passkey for it.

        **Who:** anyone.

        Returns: SignUpPublic
        """
        return self._run(_SIGN_UP_PUBLIC, (), {}, None)

    def sign_up_set(self, *, policy, confirm=None):
        """Set the sign-up policy (`POST /sign-up`, `sign_up_set`).

        The cluster's owner, once named, with a passkey (`412` first).

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            policy: body `policy`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: SignUpSet
        """
        return self._run(_SIGN_UP_SET, (), {}, {"policy": policy}, confirm=confirm)

    def sign_up_setting_set(
        self, *, id, policy, per_minute=UNSET, total=UNSET, confirm=None
    ):
        """Set who may sign up through a deployment (`PUT /deployments/{id}/sign-up`, `deployment_sign_up_setting_set`).

        A manager of the deployment, with a step-up over `deployment:{id} / __set_sign_up / { signUp }` (the whole setting): its policy (`open` or `none`), the accounts a minute it takes in the cluster (`perMinute`, 1 to 600, default 10) and in all (`total`, at least 1, default 10,000). Judged where each sign-up through it without an invite applies (`register/begin { deployment }`), so a leader cannot let anyone else in; until it is set, the deployment takes no sign-ups under the cluster's `deployments` policy. The accounts made through it so far still count against a new total. `400 REJECTED` out of bounds; `409 FEATURE_NOT_ACTIVE` below the cluster version that brings it.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            id: path
            policy: body `policy`
            per_minute: body `perMinute`
            total: body `total`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: DeploymentSignUpSet
        """
        return self._run(
            _DEPLOYMENT_SIGN_UP_SETTING_SET,
            (id,),
            {},
            {"policy": policy, "perMinute": per_minute, "total": total},
            confirm=confirm,
        )

    def transfer_accept(self, *, id, to, confirm=None):
        """Accept a deployment offered to an owner (`POST /deployments/{id}/transfer/accept`, `deployment_transfer_accept`).

        A manager of `to` (the account itself, or `MANAGE_PACKAGE` org-wide in the organization) accepts the offer to `to`, with a step-up over `deployment:{id} / __accept_deployment / { to, offeredAt }` (the offer it accepts): `to` becomes the owner, and the deployment's offers and customers' instances stay with it. The previous owner's secret values and sign-up gate are dropped (`secretsDropped` names the secrets, `gateDropped` says whether a gate went): the new owner sets its own. Until a person approves an update of a customer's instance on a sheet that names the new owner, none applies on its own. Refused before the step-up: `404 NO_TRANSFER` when it is not offered to `to`, `409 TRANSFER_STALE` once whoever offered it may no longer hand it over, `409 TRANSFER_LAPSED` 7 days after the offer, `403 DEPLOY_NOT_GRANTED` where deployments are granted and `to` holds no live deployer grant of its own, `409 RECOVERY_KEY_REQUIRED` for an organization without a recovery key, `429` past the receiver's 16 deployments. Each customer's next update sheet names the new owner.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            id: path
            to: body `to`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: DeploymentAccepted
        """
        return self._run(
            _DEPLOYMENT_TRANSFER_ACCEPT, (id,), {}, {"to": to}, confirm=confirm
        )

    def transfer_cancel(self, *, id, confirm=None):
        """Cancel the offer of a deployment (`DELETE /deployments/{id}/transfer`, `deployment_transfer_cancel`).

        A manager of its owner, or of the owner it is offered to, drops the offer, with a step-up over `deployment:{id} / __cancel_deployment_transfer / {}`. `404 NO_TRANSFER` when none waits.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            id: path
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: DeploymentTransferCancelled
        """
        return self._run(_DEPLOYMENT_TRANSFER_CANCEL, (id,), {}, {}, confirm=confirm)

    def transfer_offer(self, *, id, to, confirm=None):
        """Offer a deployment to another owner (`POST /deployments/{id}/transfer`, `deployment_transfer_offer`).

        The deployment's owner account, or an owner or admin of its organization (managing it, `MANAGE_PACKAGE`, is not enough: `403`), offers it to `to`, another account or organization, with a step-up over `deployment:{id} / __offer_deployment / { to }`. It changes hands only when a manager of `to` accepts within 7 days. One offer waits at a time: `409 TRANSFER_PENDING` until it is cancelled or lapses. `400 SAME_OWNER` for its own owner, `404` for an unknown receiver.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            id: path
            to: body `to`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: DeploymentOffered
        """
        return self._run(
            _DEPLOYMENT_TRANSFER_OFFER, (id,), {}, {"to": to}, confirm=confirm
        )

    def withdraw(self, *, id, app, confirm=None):
        """Withdraw an offer (`DELETE /deployments/{id}/apps/{app}`, `deployment_withdraw`).

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            id: path
            app: path
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: AppWithdrawn
        """
        return self._run(
            _DEPLOYMENT_WITHDRAW,
            (
                id,
                app,
            ),
            {},
            {},
            confirm=confirm,
        )


_OPS_APP_NAMES_GET = Operation(
    _ops_app_names_get,
    "ops_app_names_get",
    body="none",
    answer="json",
)
_OPS_APP_NAMES_SET = Operation(
    _ops_app_names_set,
    "ops_app_names_set",
    body=OpsAppNamesSetBody,
    answer="json",
    operator=True,
)
_OPS_APPS = Operation(
    _ops_apps,
    "ops_apps",
    body="none",
    answer="json",
)
_OPS_BACKUP = Operation(
    _ops_backup,
    "ops_backup",
    body="none",
    answer="json",
)
_OPS_BACKUP_KEY = Operation(
    _ops_backup_key,
    "ops_backup_key",
    body="none",
    answer="json",
)
_OPS_BUILD = Operation(
    _ops_build,
    "ops_build",
    body=OpsBuildBody,
    answer="json",
)
_OPS_BUILD_STATUS = Operation(
    _ops_build_status,
    "ops_build_status",
    body="none",
    answer="json",
)
_OPS_CLUSTER = Operation(
    _ops_cluster,
    "ops_cluster",
    body="none",
    answer="json",
)
_OPS_CLUSTER_OWNER = Operation(
    _ops_cluster_owner,
    "ops_cluster_owner",
    body=OpsClusterOwnerBody,
    answer="json",
    operator=True,
)
_OPS_DEPLOYER_GRANT = Operation(
    _ops_deployer_grant,
    "ops_deployer_grant",
    body=DeployerBody,
    answer="json",
    operator=True,
)
_OPS_DEPLOYER_REVOKE_DELETE = Operation(
    _ops_deployer_revoke_delete,
    "ops_deployer_revoke_delete",
    body=ProofOnly,
    answer="json",
    operator=True,
)
_OPS_DEPLOYER_REVOKE_POST = Operation(
    _ops_deployer_revoke_post,
    "ops_deployer_revoke_post",
    body=ProofOnly,
    answer="json",
    operator=True,
)
_OPS_DEPLOYMENT = Operation(
    _ops_deployment,
    "ops_deployment",
    body="none",
    answer="json",
)
_OPS_DEPLOYMENTS_GRANTED = Operation(
    _ops_deployments_granted,
    "ops_deployments_granted",
    body=ProofOnly,
    answer="json",
    operator=True,
)
_OPS_DIFFERENCES = Operation(
    _ops_differences,
    "ops_differences",
    body="none",
    answer="json",
)
_OPS_DIGEST_DIFFERENCE = Operation(
    _ops_digest_difference,
    "ops_digest_difference",
    body=OpsDigestDifferenceBody,
    answer="json",
    operator=True,
)
_OPS_DRAIN_NODE = Operation(
    _ops_drain_node, "ops_drain_node", body=ProofOnly, answer="json", operator=True
)
_OPS_GROUPS = Operation(
    _ops_groups,
    "ops_groups",
    body="none",
    answer="json",
)
_OPS_INSTANCE_CAP_GET = Operation(
    _ops_instance_cap_get,
    "ops_instance_cap_get",
    body="none",
    answer="json",
)
_OPS_INSTANCE_CAP_SET = Operation(
    _ops_instance_cap_set,
    "ops_instance_cap_set",
    body=OpsInstanceCapSetBody,
    answer="json",
    operator=True,
)
_OPS_JOB_NODE_ATTESTATION = Operation(
    _ops_job_node_attestation,
    "ops_job_node_attestation",
    body="none",
    answer="json",
)
_OPS_JOINT_ACCOUNTS_GET = Operation(
    _ops_joint_accounts_get,
    "ops_joint_accounts_get",
    body="none",
    answer="json",
)
_OPS_JOINT_ACCOUNTS_SET = Operation(
    _ops_joint_accounts_set,
    "ops_joint_accounts_set",
    body=OpsJointAccountsSetBody,
    answer="json",
    operator=True,
)
_OPS_MANAGED_PACKAGE_SET = Operation(
    _ops_managed_package_set,
    "ops_managed_package_set",
    body=OpsManagedPackageSetBody,
    answer="json",
    operator=True,
)
_OPS_MANAGED_PACKAGES = Operation(
    _ops_managed_packages,
    "ops_managed_packages",
    body="none",
    answer="json",
)
_OPS_METRICS = Operation(
    _ops_metrics,
    "ops_metrics",
    body="none",
    answer="text",
)
_OPS_ORG_UPGRADE = Operation(
    _ops_org_upgrade,
    "ops_org_upgrade",
    body=OrgUpgradeBody,
    answer="json",
    operator=True,
)
_OPS_ORG_UPGRADE_STATUS = Operation(
    _ops_org_upgrade_status,
    "ops_org_upgrade_status",
    body="none",
    answer="json",
)
_OPS_ORGS = Operation(
    _ops_orgs,
    "ops_orgs",
    body="none",
    answer="json",
)
_OPS_OUTBOUND = Operation(
    _ops_outbound, "ops_outbound", body=OpsOutboundBody, answer="json", operator=True
)
_OPS_PACKAGE_GET = Operation(
    _ops_package_get,
    "ops_package_get",
    body="none",
    answer="json",
)
_OPS_PACKAGE_INSTALL = Operation(
    _ops_package_install,
    "ops_package_install",
    body=OpsPackageInstallBody,
    answer="json",
)
_OPS_PACKAGE_LIST = Operation(
    _ops_package_list,
    "ops_package_list",
    body="none",
    answer="json",
)
_OPS_PACKAGE_UNINSTALL = Operation(
    _ops_package_uninstall,
    "ops_package_uninstall",
    body="none",
    answer="json",
)
_OPS_PACKAGE_UPLOAD = Operation(
    _ops_package_upload,
    "ops_package_upload",
    body="bytes",
    answer="json",
)
_OPS_PACKAGE_VERSION_UNINSTALL = Operation(
    _ops_package_version_uninstall,
    "ops_package_version_uninstall",
    body="none",
    answer="json",
)
_OPS_PLACEMENT = Operation(
    _ops_placement,
    "ops_placement",
    body="none",
    answer="json",
)
_OPS_POOLS_GET = Operation(
    _ops_pools_get,
    "ops_pools_get",
    body="none",
    answer="json",
)
_OPS_POOLS_SET = Operation(
    _ops_pools_set, "ops_pools_set", body=OpsPoolsSetBody, answer="json", operator=True
)
_OPS_PRICES_GET = Operation(
    _ops_prices_get,
    "ops_prices_get",
    body="none",
    answer="json",
)
_OPS_PRICES_SET = Operation(
    _ops_prices_set,
    "ops_prices_set",
    body=OpsPricesSetBody,
    answer="json",
    operator=True,
)
_OPS_QUOTAS_GET = Operation(
    _ops_quotas_get,
    "ops_quotas_get",
    body="none",
    answer="json",
)
_OPS_QUOTAS_SET = Operation(
    _ops_quotas_set, "ops_quotas_set", body=QuotaChanges, answer="json", operator=True
)
_OPS_RECEIPT_KEY = Operation(
    _ops_receipt_key,
    "ops_receipt_key",
    body="none",
    answer="json",
)
_OPS_RECOVER = Operation(
    _ops_recover,
    "ops_recover",
    body=OpsRecoverBody,
    answer="json",
)
_OPS_RECOVERY_FILES = Operation(
    _ops_recovery_files,
    "ops_recovery_files",
    body="none",
    answer="json",
)
_OPS_REGISTER_NODE = Operation(
    _ops_register_node,
    "ops_register_node",
    body=OpsRegisterNodeBody,
    answer="json",
    operator=True,
)
_OPS_RELEASE = Operation(
    _ops_release, "ops_release", body=OpsReleaseBody, answer="json", operator=True
)
_OPS_RELEASE_DEADLINE = Operation(
    _ops_release_deadline,
    "ops_release_deadline",
    body=OpsReleaseDeadlineBody,
    answer="json",
    operator=True,
)
_OPS_RELEASE_DEADLINE_LIFT = Operation(
    _ops_release_deadline_lift,
    "ops_release_deadline_lift",
    body=ProofOnly,
    answer="json",
    operator=True,
)
_OPS_REMOVE_NODE = Operation(
    _ops_remove_node,
    "ops_remove_node",
    body=ProofOnly,
    answer="json",
    operator=True,
    leader=True,
)
_OPS_RESTORE = Operation(
    _ops_restore, "ops_restore", body=OpsRestoreBody, answer="json", operator=True
)
_OPS_SECRET = Operation(
    _ops_secret,
    "ops_secret",
    body="none",
    answer="json",
)
_OPS_SECRET_CLEAR = Operation(
    _ops_secret_clear,
    "ops_secret_clear",
    body=OperatorSecretChange,
    answer="json",
    operator=True,
)
_OPS_SECRET_GRANT = Operation(
    _ops_secret_grant,
    "ops_secret_grant",
    body=OperatorSecretChange,
    answer="json",
    operator=True,
)
_OPS_SECRET_GRANTS = Operation(
    _ops_secret_grants,
    "ops_secret_grants",
    body="none",
    answer="json",
)
_OPS_SECRET_REVOKE = Operation(
    _ops_secret_revoke,
    "ops_secret_revoke",
    body=OperatorSecretChange,
    answer="json",
    operator=True,
)
_OPS_SECRET_SET = Operation(
    _ops_secret_set,
    "ops_secret_set",
    body=OpsSecretSetBody,
    answer="json",
    operator=True,
)
_OPS_SECRET_USAGE = Operation(
    _ops_secret_usage,
    "ops_secret_usage",
    body="none",
    answer="json",
)
_OPS_SECRETS = Operation(
    _ops_secrets,
    "ops_secrets",
    body="none",
    answer="json",
)
_OPS_SERVED = Operation(
    _ops_served,
    "ops_served",
    body="none",
    answer="json",
)
_OPS_SET_BACKUP_KEY = Operation(
    _ops_set_backup_key,
    "ops_set_backup_key",
    body=OpsSetBackupKeyBody,
    answer="json",
    operator=True,
)
_OPS_SET_REPLICAS = Operation(
    _ops_set_replicas,
    "ops_set_replicas",
    body=OpsSetReplicasBody,
    answer="json",
    operator=True,
    leader=True,
)
_OPS_SIGN_UP_INVITE_CREATE = Operation(
    _ops_sign_up_invite_create,
    "ops_sign_up_invite_create",
    body=OpsSignUpInviteCreateBody,
    answer="json",
    operator=True,
)
_OPS_SIGN_UP_INVITE_LIST = Operation(
    _ops_sign_up_invite_list,
    "ops_sign_up_invite_list",
    body="none",
    answer="json",
)
_OPS_SIGN_UP_INVITE_REVOKE_DELETE = Operation(
    _ops_sign_up_invite_revoke_delete,
    "ops_sign_up_invite_revoke_delete",
    body=ProofOnly,
    answer="json",
    operator=True,
)
_OPS_SIGN_UP_INVITE_REVOKE_POST = Operation(
    _ops_sign_up_invite_revoke_post,
    "ops_sign_up_invite_revoke_post",
    body=ProofOnly,
    answer="json",
    operator=True,
)
_OPS_SIGN_UP_SET = Operation(
    _ops_sign_up_set,
    "ops_sign_up_set",
    body=OpsSignUpSetBody,
    answer="json",
    operator=True,
)
_OPS_STATUS = Operation(
    _ops_status,
    "ops_status",
    body="none",
    answer="json",
)
_OPS_UPGRADE = Operation(
    _ops_upgrade, "ops_upgrade", body=OpsUpgradeBody, answer="json", operator=True
)


class Ops(Group):
    """`client.ops`: the operations core's document groups as `ops`."""

    def app_names_get(self):
        """The names packages are served at (`GET /ops/app-names`, `ops_app_names_get`).

        On fresh state. At most 64, so not paged.

        **Who:** the ops token.

        Returns: AppNames
        """
        return self._run(_OPS_APP_NAMES_GET, (), {}, None)

    def app_names_set(self, *, names, operator_proof=None):
        """Set the names packages are served at (`PUT /ops/app-names`, `ops_app_names_set`).

        Every name at once: `{name}.{apps domain}` serves its package's frontend, and a name left out is gone. A name is lowercase letters, digits and inner hyphens, at most 63 characters and not 52; the package need not be installed yet (its name answers `404` until it is). Signed over `cluster / __app_names / { names }`; `400 REJECTED` for a name that is none of these or past 64 names; `400 NOT_SERVING` on a cluster that serves no frontends; `409 FEATURE_NOT_ACTIVE` below cluster version 1.0.3.

        **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            names: body `names`
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: AppNames
        """
        return self._run(
            _OPS_APP_NAMES_SET, (), {}, {"names": names}, operator_proof=operator_proof
        )

    def apps(self, *, cursor=UNSET, limit=UNSET):
        """What each app runs (`GET /ops/apps`, `ops_apps`).

        Each app's bundle, package, publisher, who holds its upgrades and release approvals, its last upgrade, approved releases, replicas' releases and `lastWriteAt`.

        **Who:** the ops token.

        Args:
            cursor: query
            limit: query

        Returns: OpsApps
        """
        return self._run(_OPS_APPS, (), {"cursor": cursor, "limit": limit}, None)

    def backup(self, *, all_=UNSET):
        """Snapshot the apps this node leads (`POST /ops/backup`, `ops_backup`).

        Into `--backup-dir`. With `all=true`, every group this node holds, leader or not: what a node of a cluster that lost a majority still has, to found the cluster again from (`merod --bootstrap --restore-from`). `written`: how many snapshots it wrote; `backedUp`, `skipped` and `behind` name the groups it backed up, the ones the node stopped holding or leading while it ran, holds nothing of yet, or left to their leader, which answered while this node's copy was behind (skipped, not an error), and the ones backed up from a snapshot behind what the node applied. It answers once the states are written: `filesWaiting` counts the pieces of files the node's next passes have yet to copy. Any other group's failure fails the backup. One asked for while an earlier one asked for still runs is refused.

        **Who:** the ops token.

        Args:
            all_: query

        Returns: BackupWritten
        """
        return self._run(_OPS_BACKUP, (), {"all_": all_}, None)

    def backup_key(self):
        """The operator's backup key (`GET /ops/backup-key`, `ops_backup_key`).

        The X25519 public key every app's recovery-disk backups are sealed to where the operator upgrades apps (`key`, `null` while none is set).

        **Who:** the ops token.

        Returns: BackupKeyAnswer
        """
        return self._run(_OPS_BACKUP_KEY, (), {}, None)

    def build(self, *, app, minute, founding=UNSET, unproven=UNSET, brought_back=UNSET):
        """Build the state an app had at a minute (`POST /ops/apps/{app}/build`, `ops_build`).

        From the full copies and packs in the receiving node's `--backup-dir`, never relayed to another; `409 NO_BACKUP_DIR` without one, `404 BACKUP_NOT_FOUND` where no such file of the app is there. `minute` is a Unix minute (seconds since the epoch, divided by 60): the state is the one after the last entry of that minute. `founding` names the founding of the cluster it is of, needed where files of more than one are at hand (`409 FOUNDING_NOT_CLEAR`, whose `details` name them). A state the replicas are not known to have agreed on is refused `409 NOT_PROVEN` unless `unproven` is sent. `broughtBack` names a request whose uploaded backups were brought back into `{backup-dir}/.brought-back/{id}/`: the state is built from those alone, once they are all there for this app and minute, else `409 NOT_BROUGHT_BACK`. The app runs on meanwhile. Answers once the state is built, and goes on when the caller goes away (`GET` then says how it went); one is built at a time on a node, another is refused `409 BUILD_IN_PROGRESS`. The state is kept on that node for `restoreFilesKeptHours` (`GET /ops/quotas`; a day by default), for `POST /ops/apps/{app}/restore { built }`.

        **Who:** the ops token.

        Args:
            app: path
            minute: body `minute`
            founding: body `founding`
            unproven: body `unproven`
            brought_back: body `broughtBack`

        Returns: StateBuilt
        """
        return self._run(
            _OPS_BUILD,
            (app,),
            {},
            {
                "minute": minute,
                "founding": founding,
                "unproven": unproven,
                "broughtBack": brought_back,
            },
        )

    def build_status(self, *, app):
        """How the last build of an app's state went (`GET /ops/apps/{app}/build`, `ops_build_status`).

        On the receiving node, never relayed to another: whether it runs, what it built, or the error it ended with. `404 NOT_FOUND` where none was asked for lately (`restoreFilesKeptHours`).

        **Who:** the ops token.

        Args:
            app: path

        Returns: BuildStatus
        """
        return self._run(_OPS_BUILD_STATUS, (app,), {}, None)

    def cluster(self):
        """The cluster's identity (`GET /ops/cluster`, `ops_cluster`).

        The cluster's name and the identity this replica holds (hex).

        **Who:** the ops token.

        Returns: ClusterIdentity
        """
        return self._run(_OPS_CLUSTER, (), {}, None)

    def cluster_owner(self, *, owner, operator_proof=None):
        """Name the cluster's owner (`POST /ops/cluster-owner`, `ops_cluster_owner`).

        The account or organization that then runs sign-up and deployers with passkeys; once.

        **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            owner: body `owner`
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: ClusterOwnerNamed
        """
        return self._run(
            _OPS_CLUSTER_OWNER, (), {}, {"owner": owner}, operator_proof=operator_proof
        )

    def deployer_grant(self, *, deployer, until=UNSET, operator_proof=None):
        """Grant a deployer (`POST /ops/deployers`, `ops_deployer_grant`).

        An account or organization that may install where deployments are granted, `until` an RFC 3339 time.

        **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            deployer: body `deployer`
            until: body `until`
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: DeployerGranted
        """
        return self._run(
            _OPS_DEPLOYER_GRANT,
            (),
            {},
            {"deployer": deployer, "until": until},
            operator_proof=operator_proof,
        )

    def deployer_revoke_delete(self, *, key, operator_proof=None):
        """Revoke a deployer (`DELETE /ops/deployers/{key}`, `ops_deployer_revoke_delete`).

        **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            key: path
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: DeployerRevoked
        """
        return self._run(
            _OPS_DEPLOYER_REVOKE_DELETE, (key,), {}, {}, operator_proof=operator_proof
        )

    def deployer_revoke_post(self, *, key, operator_proof=None):
        """Revoke a deployer (POST) (`POST /ops/deployers/{key}/revoke`, `ops_deployer_revoke_post`).

        The same as the `DELETE`, for an HTTP client whose `DELETE` carries no body.

        **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            key: path
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: DeployerRevoked
        """
        return self._run(
            _OPS_DEPLOYER_REVOKE_POST, (key,), {}, {}, operator_proof=operator_proof
        )

    def deployment(self, *, id):
        """Whose deployment it is (`GET /ops/deployments/{id}`, `ops_deployment`).

        The owner usage from the deployment's instances is billed to: an organization's id, or an account's id (`kind: account`).

        **Who:** the ops token.

        Args:
            id: path

        Returns: OpsDeployment
        """
        return self._run(_OPS_DEPLOYMENT, (id,), {}, None)

    def deployments_granted(self, *, operator_proof=None):
        """Require deployer grants (`POST /ops/deployments/granted`, `ops_deployments_granted`).

        From now on only granted deployers install; once.

        **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: GovernanceSet
        """
        return self._run(
            _OPS_DEPLOYMENTS_GRANTED, (), {}, {}, operator_proof=operator_proof
        )

    def differences(self):
        """The differences between apps' replicas (`GET /ops/differences`, `ops_differences`).

        What waits for the operator's decision, though the replicas agree again and also for a group the app left. Every node shows what root's log has; what only the node that found it has yet (`logged: false`) and `notCompared` are the answering node's own.

        **Who:** the ops token.

        Returns: OpsDifferences
        """
        return self._run(_OPS_DIFFERENCES, (), {}, None)

    def digest_difference(
        self, *, app, group, index=UNSET, seen, right=UNSET, operator_proof=None
    ):
        """Decide which state was right where an app's replicas differed (`POST /ops/apps/{app}/digest-difference`, `ops_digest_difference`).

        Signed over `<app> / __digest_difference / { group, index, seen, right }`: a sighting of `GET /ops/differences` (its `index` and `seen`) and the `digest` of its side that was right, or the item's own `seen` with `index` and `right` left out (signed as `null`) where no replica was right. Any node takes it. It proves no state and changes no replica: replace the nodes in `replace` with `POST /ops/apps/{app}/replicas`. `409 DIFFERENCE_CHANGED`: it is not as it was signed for any more, so look again. `409 STILL_IN_GROUP`: that none was right is taken only once the app left the group, so restore it from a backup first. `409 RIGHT_SIDE_LEFT`: the app runs on the group and none of its voters had that state. `503` while nobody can say who votes.

        **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            app: path
            group: body `group`
            index: body `index`
            seen: body `seen`
            right: body `right`
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: DifferenceDecided
        """
        return self._run(
            _OPS_DIGEST_DIFFERENCE,
            (app,),
            {},
            {"group": group, "index": index, "seen": seen, "right": right},
            operator_proof=operator_proof,
        )

    def drain_node(self, *, id, operator_proof=None):
        """Drain a node before its apps move (`POST /ops/nodes/{id}/drain`, `ops_drain_node`).

        Marks a node that apps still keep replicas on as on its way out, to leave the cluster fewer than 3 replica nodes: nothing new is placed on it, tenant and session groups move their votes off it, and an app may be moved onto the nodes that stay, however few. Nothing is removed: move the apps, then `DELETE /ops/nodes/{id}`, which refuses as ever while an app is on the node. Signed as the removal is, over `cluster / __remove_node / { id }`, without spending it. Refused `400` where no other replica node stays, `409 FEATURE_NOT_ACTIVE` below cluster version 1.0.21. Again: changes nothing. Registering the node again ends the drain.

        **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            id: path
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: OpsDrainNodeResponse200
        """
        return self._run(_OPS_DRAIN_NODE, (id,), {}, {}, operator_proof=operator_proof)

    def groups(self, *, cursor=UNSET, limit=UNSET):
        """The control-plane groups on this node (`GET /ops/groups`, `ops_groups`).

        Root, every tenant group (`key`: its organization) and every session group (`key`: its shard) this node hosts, by group id: this node's `role` in each (`leader`, `voter`, `learner`, `none`), the leader, members, `lastLog`, `applied`, `lag` (entries logged here and not yet applied) and `stateBytes` (what its state's rows take here) and `backup` (its newest backup, while this node backs it up; a session group has none). Ids and counts only, as this node sees them now. Two reads' `applied` give a group's entries per second; `after` is a group id.

        **Who:** the ops token.

        Args:
            cursor: query
            limit: query

        Returns: OpsGroups
        """
        return self._run(_OPS_GROUPS, (), {"cursor": cursor, "limit": limit}, None)

    def instance_cap_get(self, *, id):
        """A deployment's instance cap (`GET /ops/deployments/{id}/instance-cap`, `ops_instance_cap_get`).

        On fresh state: its cap, the instances counted against it (those made from it, with the places installs underway hold) and the installs admitted this minute; `404` for no such deployment.

        **Who:** the ops token.

        Args:
            id: path

        Returns: InstanceCapView
        """
        return self._run(_OPS_INSTANCE_CAP_GET, (id,), {}, None)

    def instance_cap_set(
        self, *, id, total=UNSET, per_minute=UNSET, operator_proof=None
    ):
        """Cap the instances made from a deployment (`PUT /ops/deployments/{id}/instance-cap`, `ops_instance_cap_set`).

        Sets the whole cap: `total`, the instances made from it that exist at once (the apps a unit creates with one not counted), and `perMinute`, the installs the whole cluster admits in one minute of the commands' own times; a bound left out is none, and neither removes the cap. Past either, an install from it is refused `429 QUOTA_EXCEEDED` before anything is made, judged where root logs the place it holds, so two installs racing for the last place make one instance; instances that exist are kept. Signed over `cluster / __set_instance_cap / { deployment, cap }`; `404` for no such deployment, `409 FEATURE_NOT_ACTIVE` below the cluster version that brings it.

        **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            id: path
            total: body `total`
            per_minute: body `perMinute`
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: InstanceCapView
        """
        return self._run(
            _OPS_INSTANCE_CAP_SET,
            (id,),
            {},
            {"total": total, "perMinute": per_minute},
            operator_proof=operator_proof,
        )

    def job_node_attestation(self, *, id):
        """Whether the cluster accepts a job node (`GET /ops/job-nodes/{id}/attestation`, `ops_job_node_attestation`).

        Runs the check the leader makes before it sends a job node work: a quote that passes the release policy, this cluster and node, this cluster's identity, a release not retired (not the per-app release approval). `admitted` carries the attested `release`; `refused` (final), with the reason: a 400 or 404 from the node, a 2xx that is oversized or does not decode, a failed verification, or a 400 or 404 from the collateral source on the PCK certificate or TCB info request; `unreachable` (transient), with the reason: anything else, including no answer, any other status from the node and any other collateral failure. `503` when this node's directory is stale. A verified answer is reused for up to a minute.

        **Who:** the ops token.

        Args:
            id: path

        Returns: ForwardRef('JobNodeVerdictType0') | ForwardRef('JobNodeVerdictType1')
        """
        return self._run(_OPS_JOB_NODE_ATTESTATION, (id,), {}, None)

    def joint_accounts_get(self):
        """Whether joint accounts are on (`GET /ops/joint-accounts`, `ops_joint_accounts_get`).

        `{ allowed: false }` until the operator turns them on.

        **Who:** the ops token.

        Returns: JointSetting
        """
        return self._run(_OPS_JOINT_ACCOUNTS_GET, (), {}, None)

    def joint_accounts_set(self, *, allowed, operator_proof=None):
        """Turn joint accounts on or off (`POST /ops/joint-accounts`, `ops_joint_accounts_set`).

        Whether new joint accounts may be made; those already made are unaffected. Signed over `cluster / __set_joint_accounts / { allowed }`; `409 FEATURE_NOT_ACTIVE` below cluster version 1.0.3.

        **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            allowed: body `allowed`
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: OpsJointAccountsSetResponse200
        """
        return self._run(
            _OPS_JOINT_ACCOUNTS_SET,
            (),
            {},
            {"allowed": allowed},
            operator_proof=operator_proof,
        )

    def managed_package_set(
        self, *, package, signer, managed=UNSET, operator_proof=None
    ):
        """Manage a package (`POST /ops/managed-packages`, `ops_managed_package_set`).

        In any governance. While the operator manages a package (installed, and still signed by `signer`), only its approval (`POST /ops/outbound`) lets the package's apps call out, in every organization, and an organization's approval of it is refused `403 OPERATOR_MANAGED`; an organization's egress switch still turns its apps' requests off. `managed: false` stops managing it. Signed over `cluster / __manage_package / { package, signer, managed }`; `400 REJECTED` for a package not installed or signed by another signer, or past 64 managed packages.

        **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            package: body `package`
            signer: body `signer`
            managed: body `managed`
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: ManagedPackages
        """
        return self._run(
            _OPS_MANAGED_PACKAGE_SET,
            (),
            {},
            {"package": package, "signer": signer, "managed": managed},
            operator_proof=operator_proof,
        )

    def managed_packages(self, *, cursor=UNSET, limit=UNSET):
        """The packages the operator manages (`GET /ops/managed-packages`, `ops_managed_packages`).

        On fresh state: each package the operator manages, with the signer it manages it as.

        **Who:** the ops token.

        Args:
            cursor: query
            limit: query

        Returns: ManagedPackageList
        """
        return self._run(
            _OPS_MANAGED_PACKAGES, (), {"cursor": cursor, "limit": limit}, None
        )

    def metrics(self):
        """Prometheus metrics (`GET /ops/metrics`, `ops_metrics`).

        Including per-app usage for billing. `--metrics-listen ADDR` also serves it as plain `GET /metrics` there.

        **Who:** the ops token.

        Returns: str
        """
        return self._run(_OPS_METRICS, (), {}, None)

    def org_upgrade(
        self,
        *,
        org,
        package,
        version,
        team=UNSET,
        cascade=UNSET,
        migrate=UNSET,
        without_restore_point=UNSET,
        operator_proof=None,
    ):
        """An operator's upgrade run (`POST /ops/orgs/{org}/upgrade`, `ops_org_upgrade`).

        The run's first apps come with the answer; `GET /ops/orgs/{org}/upgrades/{run}` follows it page by page.

        **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            org: path
            package: body `package`
            version: body `version`
            team: body `team`
            cascade: body `cascade`
            migrate: body `migrate`
            without_restore_point: body `withoutRestorePoint`
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: UpgradeRunPage
        """
        return self._run(
            _OPS_ORG_UPGRADE,
            (org,),
            {},
            {
                "package": package,
                "version": version,
                "team": team,
                "cascade": cascade,
                "migrate": migrate,
                "withoutRestorePoint": without_restore_point,
            },
            operator_proof=operator_proof,
        )

    def org_upgrade_status(self, *, org, run, cursor=UNSET, limit=UNSET):
        """An operator's upgrade run's progress (`GET /ops/orgs/{org}/upgrades/{run}`, `ops_org_upgrade_status`).

        The run's apps come `limit` at a time, by app id, each with its status, as `GET /orgs/{org}/upgrades/{run}` answers a member.

        **Who:** the ops token.

        Args:
            org: path
            run: path
            cursor: query
            limit: query

        Returns: UpgradeRunPage
        """
        return self._run(
            _OPS_ORG_UPGRADE_STATUS,
            (
                org,
                run,
            ),
            {"cursor": cursor, "limit": limit},
            None,
        )

    def orgs(self, *, cursor=UNSET, limit=UNSET):
        """Each organization's approved releases (`GET /ops/orgs`, `ops_orgs`).

        **Who:** the ops token.

        Args:
            cursor: query
            limit: query

        Returns: OpsOrgs
        """
        return self._run(_OPS_ORGS, (), {"cursor": cursor, "limit": limit}, None)

    def outbound(self, *, package, prefixes=UNSET, replace=UNSET, operator_proof=None):
        """Approve outbound prefixes (`POST /ops/outbound`, `ops_outbound`).

        Where the operator holds outbound approvals, or, whoever holds them, for a package the operator manages (`POST /ops/managed-packages`): the approval covers its apps in every organization.

        **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            package: body `package`
            prefixes: body `prefixes`
            replace: body `replace`
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: OutboundApproved
        """
        return self._run(
            _OPS_OUTBOUND,
            (),
            {},
            {"package": package, "prefixes": prefixes, "replace": replace},
            operator_proof=operator_proof,
        )

    def package_get(self, *, package, cursor=UNSET, limit=UNSET):
        """One package the operator installed (`GET /ops/packages/{package}`, `ops_package_get`).

        The releases the operator installed, oldest first and `limit` at a time, each with its `.mpk` digest, service bundles, outbound prefixes and installer, in the shape `GET /packages/{package}` answers an account; `404` when the operator installed none of it.

        **Who:** the ops token.

        Args:
            package: path
            cursor: query
            limit: query

        Returns: Package
        """
        return self._run(
            _OPS_PACKAGE_GET, (package,), {"cursor": cursor, "limit": limit}, None
        )

    def package_install(self, *, package, version):
        """Install a release from the registry as the operator (`POST /ops/packages/install`, `ops_package_install`).

        **Who:** the ops token.

        Args:
            package: body `package`
            version: body `version`

        Returns: PackageInstalled
        """
        return self._run(
            _OPS_PACKAGE_INSTALL, (), {}, {"package": package, "version": version}
        )

    def package_list(self, *, cursor=UNSET, limit=UNSET):
        """The releases the operator installed (`GET /ops/packages`, `ops_package_list`).

        **Who:** the ops token.

        Args:
            cursor: query
            limit: query

        Returns: PackageList
        """
        return self._run(
            _OPS_PACKAGE_LIST, (), {"cursor": cursor, "limit": limit}, None
        )

    def package_uninstall(self, *, package):
        """Uninstall what the operator installed (`DELETE /ops/packages/{package}`, `ops_package_uninstall`).

        **Who:** the ops token.

        Args:
            package: path

        Returns: Uninstalled
        """
        return self._run(_OPS_PACKAGE_UNINSTALL, (package,), {}, None)

    def package_upload(self, *, body):
        """Install an uploaded release as the operator (`POST /ops/packages`, `ops_package_upload`).

        **Who:** the ops token.

        Args:
            body: the raw bytes

        Returns: PackageInstalled
        """
        return self._run(_OPS_PACKAGE_UPLOAD, (), {}, body)

    def package_version_uninstall(self, *, package, version):
        """Uninstall one operator-installed version (`DELETE /ops/packages/{package}/{version}`, `ops_package_version_uninstall`).

        **Who:** the ops token.

        Args:
            package: path
            version: path

        Returns: Uninstalled
        """
        return self._run(
            _OPS_PACKAGE_VERSION_UNINSTALL,
            (
                package,
                version,
            ),
            {},
            None,
        )

    def placement(self):
        """Where every app's replicas are (`GET /ops/placement`, `ops_placement`).

        Ids and counts only, read after a read index (`fresh`: this node caught up with the system leader); `release` is a node's attested release; `clusterVersion` is the logged cluster version (`null` until the system leader logs one).

        **Who:** the ops token.

        Returns: Placement
        """
        return self._run(_OPS_PLACEMENT, (), {}, None)

    def pools_get(self):
        """Compute pools (`GET /ops/pools`, `ops_pools_get`).

        The pools by name (absent: none set, one legacy pool), and each pool's capacity: how many runs its job nodes take at once.

        **Who:** the ops token.

        Returns: OpsPools
        """
        return self._run(_OPS_POOLS_GET, (), {}, None)

    def pools_set(self, *, pools, operator_proof=None):
        """Set the compute pools (`POST /ops/pools`, `ops_pools_set`).

        Signed over `cluster / __set_pools / { pools }`; `POOL_IN_USE` when a pool to remove still has job nodes or runs.

        **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            pools: body `pools`
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: OpsPoolsSetResponse200
        """
        return self._run(
            _OPS_POOLS_SET, (), {}, {"pools": pools}, operator_proof=operator_proof
        )

    def prices_get(self):
        """The price table (`GET /ops/prices`, `ops_prices_get`).

        In micro-units of the billing currency; `{}` until one is set.

        **Who:** the ops token.

        Returns: PriceTableView
        """
        return self._run(_OPS_PRICES_GET, (), {}, None)

    def prices_set(self, *, table, operator_proof=None):
        """Set the price table (`POST /ops/prices`, `ops_prices_set`).

        Signed over `cluster / __set_price_table / { table }`; `PRICE_VERSION` unless `version` is the current one plus one (1 for the first), `BAD_PRICES` for a zero `fuelPerVcpuSecond`.

        **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            table: body `table`
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: OpsPricesSetResponse200
        """
        return self._run(
            _OPS_PRICES_SET, (), {}, {"table": table}, operator_proof=operator_proof
        )

    def quotas_get(self):
        """The quotas (`GET /ops/quotas`, `ops_quotas_get`).

        The per-account quotas, and the per-payer overrides under `orgs`, at most `MAX_ORG_QUOTAS` (10 000), so the answer is not paged.

        **Who:** the ops token.

        Returns: QuotaSettings
        """
        return self._run(_OPS_QUOTAS_GET, (), {}, None)

    def quotas_set(
        self,
        *,
        org=UNSET,
        orgs=UNSET,
        max_apps_per_account=UNSET,
        max_bundle_bytes_per_account=UNSET,
        max_api_keys_per_account=UNSET,
        max_orgs_per_account=UNSET,
        max_accounts=UNSET,
        max_file_bytes_per_org=UNSET,
        max_concurrent_runs_per_org=UNSET,
        compute_fuel_per_org=UNSET,
        max_fuel_per_developer_per_day=UNSET,
        max_teams_per_org=UNSET,
        max_metadata_bytes_per_org=UNSET,
        max_metadata_bytes_per_account=UNSET,
        max_bodies_per_account=UNSET,
        max_view_streams_per_node=UNSET,
        max_view_streams_per_account=UNSET,
        max_view_streams_per_app=UNSET,
        max_anonymous_view_streams_per_app=UNSET,
        max_anonymous_view_streams_per_node=UNSET,
        max_egress_starts_per_minute=UNSET,
        max_export_streams_per_node=UNSET,
        max_ref_export_streams_per_node=UNSET,
        max_client_connections_per_node=UNSET,
        max_reserved_connections_per_node=UNSET,
        backup_kept_days=UNSET,
        deleted_app_backup_kept_days=UNSET,
        restore_files_kept_hours=UNSET,
        max_restore_build_hours=UNSET,
        backup_log_bytes_per_app=UNSET,
        backup_log_bytes_per_node=UNSET,
        max_concurrent_runs=UNSET,
        compute_fuel=UNSET,
        max_file_bytes=UNSET,
        max_orgs=UNSET,
        uncompressed_backups=UNSET,
        operator_proof=None,
    ):
        """Change quotas (`POST /ops/quotas`, `ops_quotas_set`).

        Changes the limits the body names, the others keep their value; signed over `cluster / __set_quotas / { quotas }` with every limit after the change. Without `org`, the cluster's limits (`GET /ops/quotas` names them); `orgs`, which that answer carries, is ignored, so its answer may be sent back changed. With `org`: one payer's `maxConcurrentRuns`, `computeFuel` (decimal string), `maxFileBytes` and `maxOrgs` (the organizations an `account:{id}` payer owns, in place of `maxOrgsPerAccount`) (`null` clears one, back to the cluster's), and no other limit. A deployment owner's payer id holds one pool for its instances, and each customer organization's own limits cap its share of it. A property that is no limit (of the cluster's, or with `org` of a payer's) is refused `400 UNKNOWN_QUOTA`.

        **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            org: body `org`
            orgs: body `orgs`
            max_apps_per_account: body `maxAppsPerAccount`
            max_bundle_bytes_per_account: body `maxBundleBytesPerAccount`
            max_api_keys_per_account: body `maxApiKeysPerAccount`
            max_orgs_per_account: body `maxOrgsPerAccount`
            max_accounts: body `maxAccounts`
            max_file_bytes_per_org: body `maxFileBytesPerOrg`
            max_concurrent_runs_per_org: body `maxConcurrentRunsPerOrg`
            compute_fuel_per_org: body `computeFuelPerOrg`
            max_fuel_per_developer_per_day: body `maxFuelPerDeveloperPerDay`
            max_teams_per_org: body `maxTeamsPerOrg`
            max_metadata_bytes_per_org: body `maxMetadataBytesPerOrg`
            max_metadata_bytes_per_account: body `maxMetadataBytesPerAccount`
            max_bodies_per_account: body `maxBodiesPerAccount`
            max_view_streams_per_node: body `maxViewStreamsPerNode`
            max_view_streams_per_account: body `maxViewStreamsPerAccount`
            max_view_streams_per_app: body `maxViewStreamsPerApp`
            max_anonymous_view_streams_per_app: body `maxAnonymousViewStreamsPerApp`
            max_anonymous_view_streams_per_node: body `maxAnonymousViewStreamsPerNode`
            max_egress_starts_per_minute: body `maxEgressStartsPerMinute`
            max_export_streams_per_node: body `maxExportStreamsPerNode`
            max_ref_export_streams_per_node: body `maxRefExportStreamsPerNode`
            max_client_connections_per_node: body `maxClientConnectionsPerNode`
            max_reserved_connections_per_node: body `maxReservedConnectionsPerNode`
            backup_kept_days: body `backupKeptDays`
            deleted_app_backup_kept_days: body `deletedAppBackupKeptDays`
            restore_files_kept_hours: body `restoreFilesKeptHours`
            max_restore_build_hours: body `maxRestoreBuildHours`
            backup_log_bytes_per_app: body `backupLogBytesPerApp`
            backup_log_bytes_per_node: body `backupLogBytesPerNode`
            max_concurrent_runs: body `maxConcurrentRuns`
            compute_fuel: body `computeFuel`
            max_file_bytes: body `maxFileBytes`
            max_orgs: body `maxOrgs`
            uncompressed_backups: body `uncompressedBackups`
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: OpsQuotasSetResponse200
        """
        return self._run(
            _OPS_QUOTAS_SET,
            (),
            {},
            {
                "org": org,
                "orgs": orgs,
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
                "maxConcurrentRuns": max_concurrent_runs,
                "computeFuel": compute_fuel,
                "maxFileBytes": max_file_bytes,
                "maxOrgs": max_orgs,
                "uncompressedBackups": uncompressed_backups,
            },
            operator_proof=operator_proof,
        )

    def receipt_key(self, *, id):
        """A node's receipt key (`GET /ops/nodes/{id}/receipt-key`, `ops_receipt_key`).

        **Who:** the ops token.

        Args:
            id: path

        Returns: ReceiptKey
        """
        return self._run(_OPS_RECEIPT_KEY, (id,), {}, None)

    def recover(self, *, system, code=UNSET):
        """Found the cluster again from its recovery disk (`POST /ops/recover`, `ops_recover`).

        On the founder started with `--bootstrap --recover-from DIR`, its system state empty: the newest `system` file in `DIR/operator/` and the apps' `code` files, each with the data key the operator opened from it (hex). Checked as founding from backups is (governance, operator key, no node of the old cluster answering), then the system group is seeded; each app waits for `POST /ops/apps/{app}/restore { recovery }`.

        **Who:** the ops token.

        Args:
            system: body `system`
            code: body `code`

        Returns: SystemRecovered
        """
        return self._run(_OPS_RECOVER, (), {}, {"system": system, "code": code})

    def recovery_files(self, *, holder=UNSET):
        """The recovery files a node reads (`GET /ops/recovery-files`, `ops_recovery_files`).

        In `--recover-from`, else `--recovery-dir`, of `holder` (`operator`, the default; `org:<id>`; `account:<id>`): each file's name, its header as signed (JSON text) and the node's Ed25519 signature over `calimero.recovery-backup.v1\\0` and those bytes (hex), for the holder's device to check before it opens a key with its own.

        **Who:** the ops token.

        Args:
            holder: query

        Returns: RecoveryFiles
        """
        return self._run(_OPS_RECOVERY_FILES, (), {"holder": holder}, None)

    def register_node(
        self, *, id, addr, zone=UNSET, role=UNSET, pool=UNSET, operator_proof=None
    ):
        """Register a node (`POST /ops/nodes`, `ops_register_node`).

        Signed with the operator key over `cluster / __register_node / { id, addr, zone }`. The system leader adds it as a learner and promotes caught-up learners while fewer than 3 voters are left; `role: job` registers a compute node (in `pool`).

        **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            id: body `id`
            addr: body `addr`
            zone: body `zone`
            role: body `role`
            pool: body `pool`
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: OpsRegisterNodeResponse200
        """
        return self._run(
            _OPS_REGISTER_NODE,
            (),
            {},
            {"id": id, "addr": addr, "zone": zone, "role": role, "pool": pool},
            operator_proof=operator_proof,
        )

    def release(self, *, version, approved=UNSET, operator_proof=None):
        """Approve a mero-tee release for every app (`POST /ops/releases`, `ops_release`).

        Where the operator holds release approvals.

        **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            version: body `version`
            approved: body `approved`
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: ApprovedReleases
        """
        return self._run(
            _OPS_RELEASE,
            (),
            {},
            {"version": version, "approved": approved},
            operator_proof=operator_proof,
        )

    def release_deadline(self, *, version, after=UNSET, operator_proof=None):
        """Set a release deadline (`POST /ops/releases/{version}/deadline`, `ops_release_deadline`).

        After `after` (RFC 3339), apps whose approver has not moved past the release may start no new work.

        **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            version: path
            after: body `after`
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: Deadlines
        """
        return self._run(
            _OPS_RELEASE_DEADLINE,
            (version,),
            {},
            {"after": after},
            operator_proof=operator_proof,
        )

    def release_deadline_lift(self, *, version, operator_proof=None):
        """Lift a release deadline (`DELETE /ops/releases/{version}/deadline`, `ops_release_deadline_lift`).

        **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            version: path
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: Deadlines
        """
        return self._run(
            _OPS_RELEASE_DEADLINE_LIFT,
            (version,),
            {},
            {},
            operator_proof=operator_proof,
        )

    def remove_node(self, *, id, operator_proof=None):
        """Remove a node (`DELETE /ops/nodes/{id}`, `ops_remove_node`).

        One no app keeps a replica on; the system leader (elsewhere `421 NOT_LEADER`); signed over `__remove_node / { id }`. `503 UNAVAILABLE` while a tenant or session group still votes on the node or is led by it: the first such answer drains the node (on the same signature, unspent) and each group's leader moves its vote off it. Nothing is removed meanwhile, and the same signed request succeeds once no group needs the node, within a reconcile or two.

        **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            id: path
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: NodeRemoved
        """
        return self._run(_OPS_REMOVE_NODE, (id,), {}, {}, operator_proof=operator_proof)

    def restore(
        self,
        *,
        app,
        backup=UNSET,
        recovery=UNSET,
        use_backup_secrets=UNSET,
        built=UNSET,
        unproven=UNSET,
        group=UNSET,
        operator_proof=None,
    ):
        """Restore an app from its sealed backup (`POST /ops/apps/{app}/restore`, `ops_restore`).

        Signed over `<app> / __restore_app / { org, backup, sha256, index, unproven, group, replicas, bundle, computeBundle, useBackupSecrets }`: the organization the app is in, the backup, the group the app leaves, the nodes and the code it runs on after. Below the cluster version of `operatorStatements`, over `{ backup, sha256 }`, for a pinned instance (its record's `lineage`) `bundle` and `computeBundle` too, and with `useBackupSecrets` also `useBackupSecrets: true`. The app keeps the secret values it had when the restore started; where its group does not confirm them, `409 PRESENT_SECRETS_UNREACHABLE` and nothing is restored, unless `useBackupSecrets` takes the backup's (only from the cluster version of `presentSecrets` on: `409 FEATURE_NOT_ACTIVE` below it). An app that waits for its backup in a cluster founded again gets the backup's without it. `built` names a state built on the receiving node (`POST /ops/apps/{app}/build`) instead of a backup, which is kept for `restoreFilesKeptHours`; one that nothing proves (`-unproven` in its name, and so in what is signed) is refused `409 NOT_PROVEN` unless `unproven` is sent. `group` names the app group the caller expects to replace: `409 APP_GROUP_CHANGED`, and nothing is changed, where the app is in another one by then. An app of an organization a joint account owns is restored only while it waits for its backup in a cluster founded again, until that restore is done (from the cluster version of `jointRestores` on: `409 FEATURE_NOT_ACTIVE` below it), and never from a state that nothing proves; any other is refused `400 REJECTED` before the signature is asked for. The bytes of the app's files come from beside the backup, `{app}/segments` of `--backup-dir` or a node that serves them; `409 RECOVERY_SEGMENTS_MISSING` names what is nowhere. The receiving node holds the backup (`backup`, in `{app}/` of its `--backup-dir` or, on the founder of a cluster founded again, of `--restore-from`, first there for an app that waits for its backup; when left out, the one an earlier restore that is not done took, else the newest of the app's present group, or after a founding of the group backed up last) and seeds the restore; answers once every replica holds the restored state: the rows restored, the backup (`format` 0, with `merod` and `release` `null`, for one written before manifests) and the app group's Raft status. `recovery` restores from a recovery-disk file instead (in the app's holder's directory under `--recover-from`, else `--recovery-dir`), opened with the data key its holder opened from it (hex); `backup` is then the file's name and `sha256` its body's. A pinned instance (its record's `lineage`) is restored only from a backup whose bundle a release of its own package and publisher ships (`409 OUTSIDE_LINEAGE`), never one older than its `floor` (`409 LINEAGE_OLDER_RELEASE`), whoever signs it, each before the signature is asked for.

        **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            app: path
            backup: body `backup`
            recovery: body `recovery`
            use_backup_secrets: body `useBackupSecrets`
            built: body `built`
            unproven: body `unproven`
            group: body `group`
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: AppRestored
        """
        return self._run(
            _OPS_RESTORE,
            (app,),
            {},
            {
                "backup": backup,
                "recovery": recovery,
                "useBackupSecrets": use_backup_secrets,
                "built": built,
                "unproven": unproven,
                "group": group,
            },
            operator_proof=operator_proof,
        )

    def secret(self, *, name):
        """One of the operator's secrets (`GET /ops/secrets/{name}`, `ops_secret`).

        Its fingerprint, scope and grants; never its value. `404` when the operator holds none of that name.

        **Who:** the ops token.

        Args:
            name: path

        Returns: OperatorSecretView
        """
        return self._run(_OPS_SECRET, (name,), {}, None)

    def secret_clear(self, *, name, version=UNSET, operator_proof=None):
        """Remove an operator's secret (`DELETE /ops/secrets/{name}`, `ops_secret_clear`).

        Its instances fall back to this node's operator values. Signed over `cluster / __clear_operator_secret / { name, version }`, the body carrying `version` beside `operatorProof` as for a set; `404` when the operator holds none of that name.

        **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            name: path
            version: body `version`
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: OperatorSecretCleared
        """
        return self._run(
            _OPS_SECRET_CLEAR,
            (name,),
            {},
            {"version": version},
            operator_proof=operator_proof,
        )

    def secret_grant(self, *, name, grantee, version=UNSET, operator_proof=None):
        """Grant an operator's secret (`PUT /ops/secrets/{name}/grants/{grantee}`, `ops_secret_grant`).

        To one instance (`app:<id>`) or every instance of an organization (`org:<id>`), which need not exist yet, or every instance created from a deployment (`deployment:<id>`), its units' members included, which must exist; an organization's grant reaches an instance only while it is in that organization, and an instance deleted, moved or handed on loses its grant (on a sharded cluster once root's mirror of its organization takes the change), as does an organization or a deployment deleted. Granting one it holds changes nothing. Signed over `cluster / __grant_operator_secret / { name, grantee, version }`, the body carrying `version` beside `operatorProof` as for a set; `400 REJECTED` for a grantee not shaped as the cluster mints ids or a deployment that does not exist, `404` when the operator holds none of that name, at most 4,096 grants per secret (`429 QUOTA_EXCEEDED`).

        **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            name: path
            grantee: path
            version: body `version`
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: OperatorSecretView
        """
        return self._run(
            _OPS_SECRET_GRANT,
            (
                name,
                grantee,
            ),
            {},
            {"version": version},
            operator_proof=operator_proof,
        )

    def secret_grants(self, *, name, cursor=UNSET, limit=UNSET):
        """Whom an operator's secret is granted to (`GET /ops/secrets/{name}/grants`, `ops_secret_grants`).

        On fresh state; `404` when the operator holds none of that name.

        **Who:** the ops token.

        Args:
            name: path
            cursor: query
            limit: query

        Returns: OperatorSecretGrants
        """
        return self._run(
            _OPS_SECRET_GRANTS, (name,), {"cursor": cursor, "limit": limit}, None
        )

    def secret_revoke(self, *, name, grantee, version=UNSET, operator_proof=None):
        """Revoke a grant of an operator's secret (`DELETE /ops/secrets/{name}/grants/{grantee}`, `ops_secret_revoke`).

        Revoking one it does not hold changes nothing. Signed over `cluster / __revoke_operator_secret / { name, grantee, version }`, the body carrying `version` beside `operatorProof` as for a set; `400 REJECTED` for a malformed grantee, `404` when the operator holds none of that name.

        **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            name: path
            grantee: path
            version: body `version`
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: OperatorSecretView
        """
        return self._run(
            _OPS_SECRET_REVOKE,
            (
                name,
                grantee,
            ),
            {},
            {"version": version},
            operator_proof=operator_proof,
        )

    def secret_set(
        self,
        *,
        name,
        value,
        packages,
        signers,
        hosts,
        limits=UNSET,
        version=UNSET,
        operator_proof=None,
    ):
        """Set an operator's secret (`PUT /ops/secrets/{name}`, `ops_secret_set`).

        A value for every instance it grants whose release declares the name, runs a package in `packages` signed by one of `signers`, and binds it to one of `hosts`; an instance's own value and its deployment's come first. Setting it again keeps its grants. Signed over `cluster / __set_operator_secret / { name, fingerprint, digest, packages, signers, hosts, version }`, never the value; `version` is the operator's secrets' change count plus one, which the `428` names (`args.version`); the signed request sends it back as `version` beside `operatorProof` (`400` without it), and one another change outdated is refused `409 OPERATOR_SECRET_VERSION` before its signature is judged. `400 BAD_SECRET` for a name outside A-Z, 0-9 and `_` or a value outside 1 to 4,096 bytes; `400 REJECTED` for `packages`, `signers` (`did:key` of an Ed25519 key) or `hosts` (lowercase, no port, at most 253 bytes) not each 1 to 16; at most 16 secrets (`429 QUOTA_EXCEEDED`); `limits` sets its monthly ceiling per grantee (#SecretLimits; none: no ceiling, which an operator granting a paid credential should not leave), signed as `limits` beside the rest when given, `400 REJECTED` when malformed, `409 FEATURE_NOT_ACTIVE` below the cluster version that brings it.

        **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            name: path
            value: body `value`
            packages: body `packages`
            signers: body `signers`
            hosts: body `hosts`
            limits: body `limits`
            version: body `version`
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: OperatorSecretView
        """
        return self._run(
            _OPS_SECRET_SET,
            (name,),
            {},
            {
                "value": value,
                "packages": packages,
                "signers": signers,
                "hosts": hosts,
                "limits": limits,
                "version": version,
            },
            operator_proof=operator_proof,
        )

    def secret_usage(self, *, name, cursor=UNSET, limit=UNSET):
        """What each grantee spent with an operator's secret this month (`GET /ops/secrets/{name}/usage`, `ops_secret_usage`).

        On fresh state: in all (`total`) and for each grantee, the requests sent carrying the secret and the units its runs reported, under each pattern of its limits, this UTC month, as the system log holds them (each node logs its runs' use every 10 s); `404` when the operator holds none of that name.

        **Who:** the ops token.

        Args:
            name: path
            cursor: query
            limit: query

        Returns: OperatorSecretUsage
        """
        return self._run(
            _OPS_SECRET_USAGE, (name,), {"cursor": cursor, "limit": limit}, None
        )

    def secrets(self, *, cursor=UNSET, limit=UNSET):
        """The operator's secrets (`GET /ops/secrets`, `ops_secrets`).

        On fresh state: each secret's fingerprint, scope and grants; never a value.

        **Who:** the ops token.

        Args:
            cursor: query
            limit: query

        Returns: OperatorSecretList
        """
        return self._run(_OPS_SECRETS, (), {"cursor": cursor, "limit": limit}, None)

    def served(self, *, cursor=UNSET, limit=UNSET):
        """Custom domains to serve (`GET /ops/served-origins`, `ops_served`).

        Every served origin a package's manager registered, by the package's label, never its name; `addedAt` is RFC 3339.

        **Who:** the ops token.

        Args:
            cursor: query
            limit: query

        Returns: ServedOrigins
        """
        return self._run(_OPS_SERVED, (), {"cursor": cursor, "limit": limit}, None)

    def set_backup_key(self, *, public_key, operator_proof=None):
        """Set the operator's backup key (`POST /ops/backup-key`, `ops_set_backup_key`).

        Signed over `operator / __set_backup_key / { publicKey }`, where the operator upgrades apps (else `403`). `publicKey`: 64 lowercase hex, an X25519 public key whose private half the operator keeps (never a node).

        **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            public_key: body `publicKey`
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: BackupKeyAnswer
        """
        return self._run(
            _OPS_SET_BACKUP_KEY,
            (),
            {},
            {"publicKey": public_key},
            operator_proof=operator_proof,
        )

    def set_replicas(self, *, app, replicas, operator_proof=None):
        """Move an app's replicas (`POST /ops/apps/{app}/replicas`, `ops_set_replicas`).

        Signed over `<app> / __set_replicas / { replicas, org }` (`org`: the organization the app is in, named from the cluster version of `operatorStatements` on; `replicas` sorted); at least `min(3, nodes)` registered nodes, a node being drained not counted (fewer only where a majority of the app's group confirms that exactly those vote in it now, and not during a restore), each on a release the app's owner approved. The set it already has answers `unchanged: true`. `status` is the app group's Raft status when the move finished (as the leader saw it).

        **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            app: path
            replicas: body `replicas`
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: ReplicasSet
        """
        return self._run(
            _OPS_SET_REPLICAS,
            (app,),
            {},
            {"replicas": replicas},
            operator_proof=operator_proof,
        )

    def sign_up_invite_create(
        self, *, token, uses=UNSET, expires_at, operator_proof=None
    ):
        """Issue a cluster sign-up invite (`POST /ops/sign-up/invites`, `ops_sign_up_invite_create`).

        **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            token: body `token`
            uses: body `uses`
            expires_at: body `expiresAt`
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: SignUpInvite
        """
        return self._run(
            _OPS_SIGN_UP_INVITE_CREATE,
            (),
            {},
            {"token": token, "uses": uses, "expiresAt": expires_at},
            operator_proof=operator_proof,
        )

    def sign_up_invite_list(self, *, cursor=UNSET, limit=UNSET):
        """Cluster sign-up invites (`GET /ops/sign-up/invites`, `ops_sign_up_invite_list`).

        **Who:** the ops token.

        Args:
            cursor: query
            limit: query

        Returns: SignUpInviteList
        """
        return self._run(
            _OPS_SIGN_UP_INVITE_LIST, (), {"cursor": cursor, "limit": limit}, None
        )

    def sign_up_invite_revoke_delete(self, *, key, operator_proof=None):
        """Withdraw a cluster sign-up invite (`DELETE /ops/sign-up/invites/{key}`, `ops_sign_up_invite_revoke_delete`).

        **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            key: path
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: InviteKey
        """
        return self._run(
            _OPS_SIGN_UP_INVITE_REVOKE_DELETE,
            (key,),
            {},
            {},
            operator_proof=operator_proof,
        )

    def sign_up_invite_revoke_post(self, *, key, operator_proof=None):
        """Withdraw a cluster sign-up invite (POST) (`POST /ops/sign-up/invites/{key}/revoke`, `ops_sign_up_invite_revoke_post`).

        For an HTTP client whose `DELETE` carries no body.

        **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            key: path
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: InviteKey
        """
        return self._run(
            _OPS_SIGN_UP_INVITE_REVOKE_POST,
            (key,),
            {},
            {},
            operator_proof=operator_proof,
        )

    def sign_up_set(self, *, policy, operator_proof=None):
        """Set the sign-up policy (`POST /ops/sign-up`, `ops_sign_up_set`).

        Refused once the cluster's owner runs sign-up.

        **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            policy: body `policy`
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: SignUpSet
        """
        return self._run(
            _OPS_SIGN_UP_SET, (), {}, {"policy": policy}, operator_proof=operator_proof
        )

    def status(self, *, cursor=UNSET, limit=UNSET):
        """The node and the cluster (`GET /ops/status`, `ops_status`).

        Counts, Raft status and governance; never app state, names or credentials. `items`: the app groups this node hosts, by app id and `limit` at a time; `apps` and `accounts` are counts; `rollback` is this node's rollback counter, `null` on a node without one.

        **Who:** the ops token.

        Args:
            cursor: query
            limit: query

        Returns: OpsStatus
        """
        return self._run(_OPS_STATUS, (), {"cursor": cursor, "limit": limit}, None)

    def upgrade(
        self,
        *,
        app,
        bundle=UNSET,
        package=UNSET,
        version=UNSET,
        service=UNSET,
        migrate=UNSET,
        without_restore_point=UNSET,
        operator_proof=None,
    ):
        """Upgrade an app as the operator (`POST /ops/apps/{app}/upgrade`, `ops_upgrade`).

        Signed over `<app> / __upgrade / { bundle, migrate, org }` (`org`: the organization the app is in, named from the cluster version of `operatorStatements` on). To a release the operator installed, where the operator holds app upgrades. A pinned instance (its record's `lineage`) is held to its package, publisher and forward order as for anyone (`409 OUTSIDE_LINEAGE`, `409 LINEAGE_OLDER_RELEASE`). `error` is the app log's error value (`null` when it ran), free-form: the app's own. A restore point is taken first, the week's way back (`POST /apps/{app}/undo`); where none can be, `503 RESTORE_POINT_NOT_TAKEN` and nothing ran, unless `withoutRestorePoint` says to go on without one.

        **Who:** the ops token. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            app: path
            bundle: body `bundle`
            package: body `package`
            version: body `version`
            service: body `service`
            migrate: body `migrate`
            without_restore_point: body `withoutRestorePoint`
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: UpgradeApplied
        """
        return self._run(
            _OPS_UPGRADE,
            (app,),
            {},
            {
                "bundle": bundle,
                "package": package,
                "version": version,
                "service": service,
                "migrate": migrate,
                "withoutRestorePoint": without_restore_point,
            },
            operator_proof=operator_proof,
        )


_ORG_ALL_APPS = Operation(
    _org_all_apps, "org_all_apps", body=AllAppsBody, answer="json", confirm=True
)
_APP_TEAM_LIST = Operation(
    _app_team_list,
    "app_team_list",
    body="none",
    answer="json",
)
_APP_TEAMS_SCOPE = Operation(
    _app_teams_scope, "app_teams_scope", body=ScopeAppsBody, answer="json", confirm=True
)
_ORG_APPS = Operation(
    _org_apps,
    "org_apps",
    body="none",
    answer="json",
)
_ORG_BACKUP_KEY = Operation(
    _org_backup_key,
    "org_backup_key",
    body="none",
    answer="json",
)
_ORG_CAPABILITIES = Operation(
    _org_capabilities,
    "org_capabilities",
    body=CapabilitiesBody,
    answer="json",
    confirm=True,
)
_ORG_CREATE = Operation(
    _org_create,
    "org_create",
    body=OrgBody,
    answer="json",
)
_ORG_DELETE = Operation(
    _org_delete, "org_delete", body=ConfirmOnly, answer="json", confirm=True
)
_ORG_EGRESS = Operation(
    _org_egress, "org_egress", body=OrgEgressBody, answer="json", confirm=True
)
_ORG_GET = Operation(
    _org_get,
    "org_get",
    body="none",
    answer="json",
)
_INVITE_CREATE = Operation(
    _invite_create, "invite_create", body=InviteBody, answer="json", confirm=True
)
_INVITE_LIST = Operation(
    _invite_list,
    "invite_list",
    body="none",
    answer="json",
)
_INVITE_REDEEM = Operation(
    _invite_redeem,
    "invite_redeem",
    body="none",
    answer="json",
)
_INVITE_REVOKE = Operation(
    _invite_revoke, "invite_revoke", body=ConfirmOnly, answer="json", confirm=True
)
_MEMBER_METADATA = Operation(
    _member_metadata,
    "member_metadata",
    body=MetadataBody,
    answer="json",
)
_MEMBER_REMOVE_TEAMS = Operation(
    _member_remove_teams,
    "member_remove_teams",
    body=TeamIdsBody,
    answer="json",
    confirm=True,
)
_MEMBER_SET_TEAMS = Operation(
    _member_set_teams,
    "member_set_teams",
    body=TeamRowsBody,
    answer="json",
    confirm=True,
)
_ORG_MEMBERS = Operation(
    _org_members,
    "org_members",
    body="none",
    answer="json",
)
_ORG_METADATA = Operation(
    _org_metadata,
    "org_metadata",
    body=MetadataBody,
    answer="json",
)
_ORG_OUTBOUND_APPROVAL = Operation(
    _org_outbound_approval,
    "org_outbound_approval",
    body=OrgOutboundApprovalBody,
    answer="json",
    confirm=True,
)
_ORG_POLICY = Operation(
    _org_policy,
    "org_policy",
    body="none",
    answer="json",
)
_ORG_POLICY_SET = Operation(
    _org_policy_set,
    "org_policy_set",
    body=UpgradePolicyBody,
    answer="json",
    confirm=True,
)
_ORG_PUBLISHER = Operation(
    _org_publisher, "org_publisher", body=PublisherBody, answer="json", confirm=True
)
_PUBLISHER_UPGRADE = Operation(
    _publisher_upgrade,
    "publisher_upgrade",
    body=PublisherUpgradeBody,
    answer="json",
    confirm=True,
)
_RECOVERY_CANCEL = Operation(
    _recovery_cancel, "recovery_cancel", body=ConfirmOnly, answer="json", confirm=True
)
_RECOVERY_FINISH = Operation(
    _recovery_finish, "recovery_finish", body=ConfirmOnly, answer="json", confirm=True
)
_RECOVERY_SET = Operation(
    _recovery_set, "recovery_set", body=RecoveryKeyBody, answer="json", confirm=True
)
_RECOVERY_START = Operation(
    _recovery_start,
    "recovery_start",
    body=RecoveryStartBody,
    answer="json",
)
_ORG_RELEASE_APPROVAL = Operation(
    _org_release_approval,
    "org_release_approval",
    body=OrgReleaseApprovalBody,
    answer="json",
    confirm=True,
)
_ORG_REMOVE_MEMBER = Operation(
    _org_remove_member,
    "org_remove_member",
    body=ConfirmOnly,
    answer="json",
    confirm=True,
)
_ORG_RENAME = Operation(
    _org_rename, "org_rename", body=RenameOrgBody, answer="json", confirm=True
)
_ORG_SET_BACKUP_KEY = Operation(
    _org_set_backup_key,
    "org_set_backup_key",
    body=BackupKeyBody,
    answer="json",
    confirm=True,
)
_ORG_SET_MEMBER = Operation(
    _org_set_member, "org_set_member", body=MemberBody, answer="json", confirm=True
)
_ORG_SETTINGS = Operation(
    _org_settings, "org_settings", body=OrgSettingsBody, answer="json", confirm=True
)
_TEAM_CREATE = Operation(
    _team_create,
    "team_create",
    body=TeamBody,
    answer="json",
)
_TEAM_DELETE = Operation(
    _team_delete, "team_delete", body=TeamDeleteBody, answer="json", confirm=True
)
_TEAM_GET = Operation(
    _team_get,
    "team_get",
    body="none",
    answer="json",
)
_TEAM_REMOVE_MEMBER = Operation(
    _team_remove_member,
    "team_remove_member",
    body=ConfirmOnly,
    answer="json",
    confirm=True,
)
_TEAM_SET_MEMBER = Operation(
    _team_set_member,
    "team_set_member",
    body=TeamMemberBody,
    answer="json",
    confirm=True,
)
_TEAM_UPDATE = Operation(
    _team_update,
    "team_update",
    body=TeamUpdateBody,
    answer="json",
)
_ORG_UPDATES = Operation(
    _org_updates,
    "org_updates",
    body="none",
    answer="json",
)
_ORG_UPGRADE = Operation(
    _org_upgrade, "org_upgrade", body=OrgUpgradeBody, answer="json", confirm=True
)
_ORG_UPGRADE_RETRY = Operation(
    _org_upgrade_retry,
    "org_upgrade_retry",
    body=OrgUpgradeRetryBody,
    answer="json",
    confirm=True,
    operator=True,
)
_ORG_UPGRADE_STATUS = Operation(
    _org_upgrade_status,
    "org_upgrade_status",
    body="none",
    answer="json",
)
_ORG_USAGE = Operation(
    _org_usage,
    "org_usage",
    body="none",
    answer="json",
)


class Orgs(Group):
    """`client.orgs`: the operations core's document groups as `orgs`."""

    def all_apps(self, *, org, account, all_apps, confirm=None):
        """Give a member every app added later (`POST /orgs/{org}/all-apps`, `org_all_apps`).

        Or stop it (`allApps: false`); apps already there are not touched. The owner or an admin; `412` first.

        **Who:** a passkey session (an API key is refused). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            org: path
            account: body `account`
            all_apps: body `allApps`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: OrgAllAppsResponse200
        """
        return self._run(
            _ORG_ALL_APPS,
            (org,),
            {},
            {"account": account, "allApps": all_apps},
            confirm=confirm,
        )

    def app_team_list(self, *, org, cursor=UNSET, limit=UNSET):
        """The organization's app teams (`GET /orgs/{org}/app-teams`, `app_team_list`).

        A member: each app team's package, id, name, `join`, member count, default capabilities, and whether the caller is in it or manages it (a guest: only their own).

        **Who:** signed in (a session or an API key).

        Args:
            org: path
            cursor: query
            limit: query

        Returns: AppTeamList
        """
        return self._run(
            _APP_TEAM_LIST, (org,), {"cursor": cursor, "limit": limit}, None
        )

    def app_teams_scope(self, *, org, apps=UNSET, shared=UNSET, confirm=None):
        """Give apps app teams, or open or close one (`POST /orgs/{org}/app-teams`, `app_teams_scope`).

        The owner or an admin; `keep` names who stays when a team closes; `childTeams` says whether the app team's members make restricted teams below it (private channels), adding or removing `CREATE_CHILD_TEAM` (absent: as they are). Naming `join` or `childTeams` on any package leaves `shared` unset to mean no other team. `412` first.

        **Who:** a passkey session (an API key is refused). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            org: path
            apps: body `apps`
            shared: body `shared`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: AppTeamsScoped
        """
        return self._run(
            _APP_TEAMS_SCOPE,
            (org,),
            {},
            {"apps": apps, "shared": shared},
            confirm=confirm,
        )

    def apps(self, *, org, cursor=UNSET, limit=UNSET):
        """The organization's apps (`GET /orgs/{org}/apps`, `org_apps`).

        As `GET /auth/apps`, for the apps the caller reaches or manages; `404` to a non-member.

        **Who:** signed in (a session or an API key).

        Args:
            org: path
            cursor: query
            limit: query

        Returns: AppsReport
        """
        return self._run(_ORG_APPS, (org,), {"cursor": cursor, "limit": limit}, None)

    def backup_key(self, *, org):
        """The organization's backup key (`GET /orgs/{org}/backup-key`, `org_backup_key`).

        The X25519 public key its apps' recovery-disk backups are sealed to (`key`, `null` while none is set), and how many apps that covers. Any member; `404` outside the organization.

        **Who:** an account holder (a passkey session not bound to an app's frontend).

        Args:
            org: path

        Returns: BackupKeyAnswer
        """
        return self._run(_ORG_BACKUP_KEY, (org,), {}, None)

    def capabilities(
        self, *, org, account=UNSET, team=UNSET, capabilities, confirm=None
    ):
        """Set capabilities (`POST /orgs/{org}/capabilities`, `org_capabilities`).

        A member's (`account`), in a team (`team`), or a team's default; the capability bits. `412` first.

        **Who:** a passkey session (an API key is refused). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            org: path
            account: body `account`
            team: body `team`
            capabilities: body `capabilities`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: OrgCapabilitiesResponse200
        """
        return self._run(
            _ORG_CAPABILITIES,
            (org,),
            {},
            {"account": account, "team": team, "capabilities": capabilities},
            confirm=confirm,
        )

    def create(self, *, name, recovery_key=UNSET, capabilities=UNSET):
        """Create an organization (`POST /orgs`, `org_create`).

        `recoveryKey` is the public half of an organization recovery key. `capabilities` (bits) is what members can do unless set for them, in place of the default. A sign-up makes no organization: an account's are those it creates here (or with a `standalone` instance) or is invited to.

        **Who:** a passkey session (an API key is refused).

        Args:
            name: body `name`
            recovery_key: body `recoveryKey`
            capabilities: body `capabilities`

        Returns: OrgCreated
        """
        return self._run(
            _ORG_CREATE,
            (),
            {},
            {"name": name, "recoveryKey": recovery_key, "capabilities": capabilities},
        )

    def delete(self, *, org, confirm=None):
        """Delete an organization (`DELETE /orgs/{org}`, `org_delete`).

        With its teams, invites and apps; the owner. `apps`: the apps deleted with it.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            org: path
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: OrgDeleted
        """
        return self._run(_ORG_DELETE, (org,), {}, {}, confirm=confirm)

    def egress(self, *, org, egress, confirm=None):
        """Turn the organization's egress off or on (`POST /orgs/{org}/egress`, `org_egress`).

        `egress: false` turns egress off for every app of the organization: once the node that runs an app has the change, no outbound request leaves the cluster for it, a running action's neither, whatever its release declares and whatever an approval (the organization's or the operator's) says, and the organization approves no new outbound host (`409 EGRESS_OFF`). `egress: true` turns it back on, a red change made only on the consent page (`kind: setEgress`); from any other client `403 CONSENT_PAGE_REQUIRED`. The owner or an admin, with a passkey (`412` first); `403` to a member below admin, `404` to anyone outside it.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            org: path
            egress: body `egress`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: EgressSet
        """
        return self._run(_ORG_EGRESS, (org,), {}, {"egress": egress}, confirm=confirm)

    def get(self, *, org, cursor=UNSET, limit=UNSET):
        """One organization (`GET /orgs/{org}`, `org_get`).

        As the directory records it, with only the teams the caller reaches or manages and the people they see; and its `mode` (from its app teams), the accounts that may approve its releases (`releaseApprovers`), the keys it publishes under (`publishes`), and `newWorkStopped`: the release whose passed deadline stops new work in it (`after`, RFC 3339), `null` when none does. All its teams (at most `MAX_TEAMS_PER_ORG`) are in every page; its people (`members`, `capabilities`, `memberMetadata`, `allApps`) come `limit` at a time, by account (the caller's own rows are in every page), and `next` is the `cursor` of the next page, `null` on the last.

        **Who:** signed in (a session or an API key).

        Args:
            org: path
            cursor: query
            limit: query

        Returns: Org
        """
        return self._run(_ORG_GET, (org,), {"cursor": cursor, "limit": limit}, None)

    def invite_create(
        self,
        *,
        org,
        role,
        teams=UNSET,
        ttl_secs=UNSET,
        uses=UNSET,
        all_apps=UNSET,
        capabilities=UNSET,
        confirm=None,
    ):
        """Make an invite (`POST /orgs/{org}/invites`, `invite_create`).

        A token for `role` and `teams`, `uses` times within `ttlSecs`; `allApps` (an admin's) also gives every app added later; `capabilities` (bits) is what a new member gets as their own setting, no more than the creator holds (`403`). `412` first.

        **Who:** a passkey session (an API key is refused). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            org: path
            role: body `role`
            teams: body `teams`
            ttl_secs: body `ttlSecs`
            uses: body `uses`
            all_apps: body `allApps`
            capabilities: body `capabilities`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: InviteMade
        """
        return self._run(
            _INVITE_CREATE,
            (org,),
            {},
            {
                "role": role,
                "teams": teams,
                "ttlSecs": ttl_secs,
                "uses": uses,
                "allApps": all_apps,
                "capabilities": capabilities,
            },
            confirm=confirm,
        )

    def invite_list(self, *, org, cursor=UNSET, limit=UNSET):
        """The organization's invites (`GET /orgs/{org}/invites`, `invite_list`).

        Their keys and terms, never a token: `expiresAt` Unix seconds; `createdBy` and `createdAt` are `null` on an invite from before they were kept.

        **Who:** a passkey session (an API key is refused).

        Args:
            org: path
            cursor: query
            limit: query

        Returns: InviteList
        """
        return self._run(_INVITE_LIST, (org,), {"cursor": cursor, "limit": limit}, None)

    def invite_redeem(self, *, token):
        """Join with an invite (`POST /invites/{token}/redeem`, `invite_redeem`).

        No passkey prompt: the node signs the redemption with the token's key. Answers the organization joined; for an instance invite, the instance (`app`) and its organization, and `member`: whether the redeemer was named as a member of it (else a guest, never made a member). An instance invite always names a member of its organization; anyone else is refused `409 GUESTS_NOT_ALLOWED` unless the instance's release says `guests: allowed` and its organization's `allowGuests` is on, judged as the redemption applies.

        **Who:** a passkey session (an API key is refused).

        Args:
            token: path

        Returns: InviteRedeemed
        """
        return self._run(_INVITE_REDEEM, (token,), {}, None)

    def invite_revoke(self, *, org, key, confirm=None):
        """Revoke an invite (`DELETE /orgs/{org}/invites/{key}`, `invite_revoke`).

        **Who:** a passkey session (an API key is refused). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            org: path
            key: path
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: InviteRevokeResponse200
        """
        return self._run(
            _INVITE_REVOKE,
            (
                org,
                key,
            ),
            {},
            {},
            confirm=confirm,
        )

    def member_metadata(self, *, org, account, metadata):
        """Set a member's metadata (`POST /orgs/{org}/members/{account}/metadata`, `member_metadata`).

        `metadata` is the caller's own JSON, free-form, kept as given.

        **Who:** signed in (a session or an API key).

        Args:
            org: path
            account: path
            metadata: body `metadata`

        Returns: MemberMetadataResponse200
        """
        return self._run(
            _MEMBER_METADATA,
            (
                org,
                account,
            ),
            {},
            {"metadata": metadata},
        )

    def member_remove_teams(self, *, org, account, teams, confirm=None):
        """Remove a member from several teams, or leave them (`DELETE /orgs/{org}/members/{account}/teams`, `member_remove_teams`).

        Each judged as `DELETE /orgs/{org}/teams/{team}/members/{account}` would judge it, and none taken unless every one may be. 1 to 64 distinct teams; one passkey, `412` first.

        **Who:** a passkey session (an API key is refused). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            org: path
            account: path
            teams: body `teams`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: MemberRemoveTeamsResponse200
        """
        return self._run(
            _MEMBER_REMOVE_TEAMS,
            (
                org,
                account,
            ),
            {},
            {"teams": teams},
            confirm=confirm,
        )

    def member_set_teams(self, *, org, account, teams, confirm=None):
        """Set a member's rows in several teams (`POST /orgs/{org}/members/{account}/teams`, `member_set_teams`).

        Each team judged as `POST /orgs/{org}/teams/{team}/members` would judge it, and none set unless every one may be (a row's absent `role` is `member`; absent `capabilities`, a new row takes the defaults and an existing row keeps its own). 1 to 64 distinct teams; one passkey, `412` first.

        **Who:** a passkey session (an API key is refused). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            org: path
            account: path
            teams: body `teams`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: MemberSetTeamsResponse200
        """
        return self._run(
            _MEMBER_SET_TEAMS,
            (
                org,
                account,
            ),
            {},
            {"teams": teams},
            confirm=confirm,
        )

    def members(self, *, org, detail=UNSET, cursor=UNSET, limit=UNSET):
        """Members' lockout risk (`GET /orgs/{org}/members`, `org_members`).

        `detail=security` (the only listing: without it, or with another value, `400 BAD_REQUEST`), the owner or an admin: each member's passkeys (`1`, `2` or `"3+"`), recovery code, last active UTC day and sessions. `403` below admin, `404` outside the organization.

        **Who:** an account holder (a passkey session not bound to an app's frontend).

        Args:
            org: path
            detail: query
            cursor: query
            limit: query

        Returns: MemberSecurityList
        """
        return self._run(
            _ORG_MEMBERS,
            (org,),
            {
                "detail": Operation.enum(OrgMembersDetail, detail),
                "cursor": cursor,
                "limit": limit,
            },
            None,
        )

    def metadata(self, *, org, metadata):
        """Set an organization's metadata (`POST /orgs/{org}/metadata`, `org_metadata`).

        `metadata` is the caller's own JSON, free-form, kept as given.

        **Who:** signed in (a session or an API key).

        Args:
            org: path
            metadata: body `metadata`

        Returns: OrgMetadataResponse200
        """
        return self._run(_ORG_METADATA, (org,), {}, {"metadata": metadata})

    def outbound_approval(
        self, *, org, package, prefixes=UNSET, replace=UNSET, confirm=None
    ):
        """Approve outbound prefixes for the organization's apps (`POST /orgs/{org}/outbound`, `org_outbound_approval`).

        The owner; `412` first. `409 EGRESS_OFF` while the organization's egress is off; `403 OPERATOR_MANAGED` for a package the operator manages, whose prefixes only the operator approves.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            org: path
            package: body `package`
            prefixes: body `prefixes`
            replace: body `replace`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: OutboundApproved
        """
        return self._run(
            _ORG_OUTBOUND_APPROVAL,
            (org,),
            {},
            {"package": package, "prefixes": prefixes, "replace": replace},
            confirm=confirm,
        )

    def policy(self, *, org):
        """The organization's update policy (`GET /orgs/{org}/upgrade-policy`, `org_policy`).

        For its members: the policy each of its apps without one of its own follows (`source: default` until an owner or admin sets one).

        **Who:** a passkey session (an API key is refused).

        Args:
            org: path

        Returns: PolicyView
        """
        return self._run(_ORG_POLICY, (org,), {}, None)

    def policy_set(self, *, org, policy=UNSET, confirm=None):
        """Set the organization's update policy (`POST /orgs/{org}/upgrade-policy`, `org_policy_set`).

        The owner or an admin, with a step-up over `org:<org> / __set_upgrade_policy / { app: null, policy }`; `policy: null` (or left out) drops it (the defaults). `holdHours` outside 24 to 168 is `400 BAD_UPGRADE_POLICY` before the step-up.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            org: path
            policy: body `policy`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: PolicyView
        """
        return self._run(
            _ORG_POLICY_SET, (org,), {}, {"policy": policy}, confirm=confirm
        )

    def publisher(self, *, org, signer_id, public_key, signature, confirm=None):
        """Bind a package signing key (`POST /orgs/{org}/publishers`, `org_publisher`).

        The key's signature over the binding proves the organization holds it; then its `MANAGE_PACKAGE` holders upgrade the apps of packages that name `publisher`. Answers the key's binding generation now.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            org: path
            signer_id: body `signerId`
            public_key: body `publicKey`
            signature: body `signature`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: PublisherBound
        """
        return self._run(
            _ORG_PUBLISHER,
            (org,),
            {},
            {"signerId": signer_id, "publicKey": public_key, "signature": signature},
            confirm=confirm,
        )

    def publisher_upgrade(
        self,
        *,
        org,
        package,
        version,
        migrate=UNSET,
        without_restore_point=UNSET,
        confirm=None,
    ):
        """Upgrade every instance of a publisher's package (`POST /orgs/{org}/packages/{package}/upgrade`, `publisher_upgrade`).

        An upgrade run, by an owner or admin of the publisher organization, over the apps that run the package in the organizations they are an owner or admin of (the publisher's own included), never another organization's: those are upgraded by their own owner and admins.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            org: path
            package: path
            version: body `version`
            migrate: body `migrate`
            without_restore_point: body `withoutRestorePoint`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: UpgradeRunPage
        """
        return self._run(
            _PUBLISHER_UPGRADE,
            (
                org,
                package,
            ),
            {},
            {
                "version": version,
                "migrate": migrate,
                "withoutRestorePoint": without_restore_point,
            },
            confirm=confirm,
        )

    def recovery_cancel(self, *, org, confirm=None):
        """Cancel an organization recovery (`POST /orgs/{org}/recovery/cancel`, `recovery_cancel`).

        The owner; `412` first.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            org: path
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: RecoveryCancelResponse200
        """
        return self._run(_RECOVERY_CANCEL, (org,), {}, {}, confirm=confirm)

    def recovery_finish(self, *, org, confirm=None):
        """Finish an organization recovery (`POST /orgs/{org}/recovery/finish`, `recovery_finish`).

        The account that started it, once `readyAt` passed; `412` first.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            org: path
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: RecoveryFinished
        """
        return self._run(_RECOVERY_FINISH, (org,), {}, {}, confirm=confirm)

    def recovery_set(self, *, org, public_key=UNSET, confirm=None):
        """Set the organization's recovery key (`POST /orgs/{org}/recovery`, `recovery_set`).

        Set or rotate it (`publicKey`: base64url Ed25519 public key), or remove it (`publicKey: null`; an absent `publicKey` removes it too); the owner; cancels a recovery under way. `412` first. An organization that owns a deployment keeps its key: removing it is `409 RECOVERY_KEY_REQUIRED` before the step-up (rotating stays allowed).

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            org: path
            public_key: body `publicKey`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: RecoverySetResponse200
        """
        return self._run(
            _RECOVERY_SET, (org,), {}, {"publicKey": public_key}, confirm=confirm
        )

    def recovery_start(self, *, org, nonce, signature):
        """Start an organization recovery (`POST /orgs/{org}/recovery/start`, `recovery_start`).

        The recovery seed's signature handing the organization to the caller.

        **Who:** an account holder (a passkey session not bound to an app's frontend).

        Args:
            org: path
            nonce: body `nonce`
            signature: body `signature`

        Returns: RecoveryStarted
        """
        return self._run(
            _RECOVERY_START, (org,), {}, {"nonce": nonce, "signature": signature}
        )

    def release_approval(self, *, org, version, approved=UNSET, confirm=None):
        """Approve a mero-tee release for the organization's apps (`POST /orgs/{org}/releases`, `org_release_approval`).

        The owner; `412` first.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            org: path
            version: body `version`
            approved: body `approved`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: ApprovedReleases
        """
        return self._run(
            _ORG_RELEASE_APPROVAL,
            (org,),
            {},
            {"version": version, "approved": approved},
            confirm=confirm,
        )

    def remove_member(self, *, org, account, confirm=None):
        """Remove a member, or leave (`DELETE /orgs/{org}/members/{account}`, `org_remove_member`).

        `412` first; the retry's JSON body is `{ confirm }`.

        **Who:** a passkey session (an API key is refused). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            org: path
            account: path
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: OrgRemoveMemberResponse200
        """
        return self._run(
            _ORG_REMOVE_MEMBER,
            (
                org,
                account,
            ),
            {},
            {},
            confirm=confirm,
        )

    def rename(self, *, org, name, confirm=None):
        """Rename an organization (`POST /orgs/{org}/name`, `org_rename`).

        The owner or an admin, to a name that fits as a new organization's would; `412` first.

        **Who:** a passkey session (an API key is refused). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            org: path
            name: body `name`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: OrgRenamed
        """
        return self._run(_ORG_RENAME, (org,), {}, {"name": name}, confirm=confirm)

    def set_backup_key(self, *, org, public_key, confirm=None):
        """Set the organization's backup key (`POST /orgs/{org}/backup-key`, `org_set_backup_key`).

        `publicKey`: 64 lowercase hex, an X25519 public key whose private half its holder keeps (never a node). Those who upgrade all the organization's apps (org-wide `MANAGE_PACKAGE`), where owners upgrade apps; replaces the key before. `412` first.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            org: path
            public_key: body `publicKey`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: BackupKeyAnswer
        """
        return self._run(
            _ORG_SET_BACKUP_KEY, (org,), {}, {"publicKey": public_key}, confirm=confirm
        )

    def set_member(self, *, org, account, role, confirm=None):
        """Set a member's role (`POST /orgs/{org}/members`, `org_set_member`).

        `owner` moves ownership. `412` first.

        **Who:** a passkey session (an API key is refused). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            org: path
            account: body `account`
            role: body `role`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: OrgSetMemberResponse200
        """
        return self._run(
            _ORG_SET_MEMBER,
            (org,),
            {},
            {"account": account, "role": role},
            confirm=confirm,
        )

    def settings(
        self,
        *,
        org,
        allow_guests=UNSET,
        allow_public_links=UNSET,
        allow_embedding=UNSET,
        confirm=None,
    ):
        """Change the organization's settings (`POST /orgs/{org}/settings`, `org_settings`).

        `allowGuests` (default on): whether its instances take guests, accounts named on one instance (an `account` grant) that are not members, where the instance's release allows them too (`guests: allowed` in its signed manifest); off, every guest stops reaching its instances at their next request. `allowPublicLinks` (default on): whether its instances' public links admit visitors; off, creating one is refused and existing ones admit nobody at the visitor's next call. `allowEmbedding` (default on): whether other websites may frame its instances' pages, where the instance's release marks them and its owner named the websites (`PUT /apps/{app}/embed-sites`); off, every page is served with `frame-ancestors 'self'` from the next request; it needs a cluster version that brings `embedSites` (`409 FEATURE_NOT_ACTIVE`, before the step-up). A setting left out is kept; none is `400`. The owner or an admin; `412` first.

        **Who:** a passkey session (an API key is refused). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            org: path
            allow_guests: body `allowGuests`
            allow_public_links: body `allowPublicLinks`
            allow_embedding: body `allowEmbedding`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: OrgSettingsSet
        """
        return self._run(
            _ORG_SETTINGS,
            (org,),
            {},
            {
                "allowGuests": allow_guests,
                "allowPublicLinks": allow_public_links,
                "allowEmbedding": allow_embedding,
            },
            confirm=confirm,
        )

    def team_create(self, *, org, name, parent=UNSET, join):
        """Create a team (`POST /orgs/{org}/teams`, `team_create`).

        An admin, a lead of `parent`, a member with `CREATE_TEAM` at the top, or a member who holds `CREATE_CHILD_TEAM` under `parent` (a restricted team only). A package-bound session: only its own package's teams (its app team and the teams below it): `parent` one of them.

        **Who:** a passkey session (an API key is refused).

        Args:
            org: path
            name: body `name`
            parent: body `parent`
            join: body `join`

        Returns: TeamCreated
        """
        return self._run(
            _TEAM_CREATE, (org,), {}, {"name": name, "parent": parent, "join": join}
        )

    def team_delete(self, *, org, team, keep_apps=UNSET, confirm=None):
        """Delete a team (`DELETE /orgs/{org}/teams/{team}`, `team_delete`).

        With the teams below it. The instances only those teams admit (each of whose team grants goes, with no grant to the organization) are deleted with it (`apps`), unless `keepApps: true`: then they stay (`keptApps`), each without those teams' grants and with its other grants (named members, guests, `anyone`, public links), or, with none left, an empty grant list (only its owner reaches it). An instance another team or the organization admits only loses the deleted teams' grants either way. With such instances, the passkey is over `{ team, apps }` (plus `keepApps: true` when set), and the `412`'s details list `apps` and `keepApps`, so the approver sees what happens to them. A package-bound session: only its own package's teams (its app team and the teams below it): a team below its app team whose apps are all its package's.

        **Who:** a passkey session (an API key is refused). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            org: path
            team: path
            keep_apps: body `keepApps`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: TeamDeleted
        """
        return self._run(
            _TEAM_DELETE,
            (
                org,
                team,
            ),
            {},
            {"keepApps": keep_apps},
            confirm=confirm,
        )

    def team_get(self, *, org, team):
        """One team (`GET /orgs/{org}/teams/{team}`, `team_get`).

        **Who:** signed in (a session or an API key).

        Args:
            org: path
            team: path

        Returns: TeamView
        """
        return self._run(
            _TEAM_GET,
            (
                org,
                team,
            ),
            {},
            None,
        )

    def team_remove_member(self, *, org, team, account, confirm=None):
        """Remove a team member, or leave (`DELETE /orgs/{org}/teams/{team}/members/{account}`, `team_remove_member`).

        A package-bound session: only its own package's teams (its app team and the teams below it).

        **Who:** a passkey session (an API key is refused). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            org: path
            team: path
            account: path
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: TeamRemoveMemberResponse200
        """
        return self._run(
            _TEAM_REMOVE_MEMBER,
            (
                org,
                team,
                account,
            ),
            {},
            {},
            confirm=confirm,
        )

    def team_set_member(
        self,
        *,
        org,
        team,
        account,
        lead=UNSET,
        role=UNSET,
        capabilities=UNSET,
        confirm=None,
    ):
        """Add or change a team member (`POST /orgs/{org}/teams/{team}/members`, `team_set_member`).

        A package-bound session: only its own package's teams (its app team and the teams below it).

        **Who:** a passkey session (an API key is refused). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            org: path
            team: path
            account: body `account`
            lead: body `lead`
            role: body `role`
            capabilities: body `capabilities`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: TeamSetMemberResponse200
        """
        return self._run(
            _TEAM_SET_MEMBER,
            (
                org,
                team,
            ),
            {},
            {
                "account": account,
                "lead": lead,
                "role": role,
                "capabilities": capabilities,
            },
            confirm=confirm,
        )

    def team_update(
        self, *, org, team, name=UNSET, join=UNSET, parent=UNSET, metadata=UNSET
    ):
        """Update a team (`POST /orgs/{org}/teams/{team}`, `team_update`).

        Rename, open or restrict, move under another parent, or set its metadata (the caller's own JSON, free-form, kept as given). `parent` absent leaves the team where it is; `parent: null` (an explicit null) moves it to the top; a team id moves it under that team. A package-bound session: only its own package's teams (its app team and the teams below it): a team below its app team, moved only within.

        **Who:** a passkey session (an API key is refused).

        Args:
            org: path
            team: path
            name: body `name`
            join: body `join`
            parent: body `parent`
            metadata: body `metadata`

        Returns: TeamUpdateResponse200
        """
        return self._run(
            _TEAM_UPDATE,
            (
                org,
                team,
            ),
            {},
            {"name": name, "join": join, "parent": parent, "metadata": metadata},
        )

    def updates(self, *, org, cursor=UNSET, limit=UNSET):
        """Updates waiting across an organization's apps (`GET /orgs/{org}/updates`, `org_updates`).

        For its owner and admins (`403` to other members, `404` to anyone else): its apps, by id, at most 50 read per page, that have an update available or a first approval waiting, each as `GET /apps/{app}/update` answers it with the app's `name`; `policy` is the organization's; a page ends at `limit` updates or the apps read, so it may hold fewer than `limit` with a `next`.

        **Who:** an account holder (a passkey session not bound to an app's frontend).

        Args:
            org: path
            cursor: query
            limit: query

        Returns: OrgUpdates
        """
        return self._run(_ORG_UPDATES, (org,), {"cursor": cursor, "limit": limit}, None)

    def upgrade(
        self,
        *,
        org,
        package,
        version,
        team=UNSET,
        cascade=UNSET,
        migrate=UNSET,
        without_restore_point=UNSET,
        confirm=None,
    ):
        """Start an upgrade run (`POST /orgs/{org}/upgrade`, `org_upgrade`).

        Upgrade every app of the organization (or of `team`, with `cascade` its subtree) that runs `package` to `version`, with one passkey assertion over the whole run; the organization's owner or an admin. Each app is upgraded as `POST /apps/{app}/upgrade` would; `GET /orgs/{org}/upgrades/{run}` follows it.

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            org: path
            package: body `package`
            version: body `version`
            team: body `team`
            cascade: body `cascade`
            migrate: body `migrate`
            without_restore_point: body `withoutRestorePoint`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: UpgradeRunPage
        """
        return self._run(
            _ORG_UPGRADE,
            (org,),
            {},
            {
                "package": package,
                "version": version,
                "team": team,
                "cascade": cascade,
                "migrate": migrate,
                "withoutRestorePoint": without_restore_point,
            },
            confirm=confirm,
        )

    def upgrade_retry(self, *, org, run, confirm=None, operator_proof=None):
        """Retry an upgrade run's failed apps (`POST /orgs/{org}/upgrades/{run}/retry`, `org_upgrade_retry`).

        As a new run under the same terms: a passkey step-up for a member's run, the operator's signature for an operator's run (with the ops token).

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            org: path
            run: path
            confirm: a passkey for the step-up, a ready `confirm`, or False
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: UpgradeRunPage
        """
        return self._run(
            _ORG_UPGRADE_RETRY,
            (
                org,
                run,
            ),
            {},
            {},
            confirm=confirm,
            operator_proof=operator_proof,
        )

    def upgrade_status(self, *, org, run, cursor=UNSET, limit=UNSET):
        """An upgrade run's progress (`GET /orgs/{org}/upgrades/{run}`, `org_upgrade_status`).

        A member of the organization. The run's apps come `limit` at a time, by app id, each with its status.

        **Who:** signed in (a session or an API key).

        Args:
            org: path
            run: path
            cursor: query
            limit: query

        Returns: UpgradeRunPage
        """
        return self._run(
            _ORG_UPGRADE_STATUS,
            (
                org,
                run,
            ),
            {"cursor": cursor, "limit": limit},
            None,
        )

    def usage(self, *, org):
        """An organization's usage (`GET /orgs/{org}/usage`, `org_usage`).

        An admin: how many apps the organization develops, what their runs used today (decimal strings) and the cluster's quotas; a member gets `403`.

        **Who:** signed in (a session or an API key).

        Args:
            org: path

        Returns: OrgUsage
        """
        return self._run(_ORG_USAGE, (org,), {}, None)


_BUNDLE_PUT = Operation(
    _bundle_put,
    "bundle_put",
    body="bytes",
    answer="json",
)
_PACKAGE_CAPABILITIES = Operation(
    _package_capabilities,
    "package_capabilities",
    body="none",
    answer="json",
)
_PACKAGE_FRONTEND = Operation(
    _package_frontend,
    "package_frontend",
    body="none",
    answer="json",
)
_PACKAGE_GET = Operation(
    _package_get,
    "package_get",
    body="none",
    answer="json",
)
_PACKAGE_HANDOVER = Operation(
    _package_handover,
    "package_handover",
    body=HandoverBody,
    answer="json",
)
_PACKAGE_HANDOVER_STATE = Operation(
    _package_handover_state,
    "package_handover_state",
    body="none",
    answer="json",
)
_PACKAGE_INSTALL = Operation(
    _package_install,
    "package_install",
    body=PackageInstallBody,
    answer="json",
)
_PACKAGE_LIST = Operation(
    _package_list,
    "package_list",
    body="none",
    answer="json",
)
_ORIGINS_ADD = Operation(
    _origins_add, "origins_add", body=OriginsAddBody, answer="json", confirm=True
)
_ORIGINS_LIST = Operation(
    _origins_list,
    "origins_list",
    body="none",
    answer="json",
)
_ORIGINS_REMOVE = Operation(
    _origins_remove,
    "origins_remove",
    body=OriginsRemoveBody,
    answer="json",
    confirm=True,
)
_PACKAGE_RECIPES = Operation(
    _package_recipes,
    "package_recipes",
    body="none",
    answer="json",
)
_PACKAGE_UNINSTALL = Operation(
    _package_uninstall,
    "package_uninstall",
    body="none",
    answer="json",
)
_PACKAGE_UPLOAD = Operation(
    _package_upload,
    "package_upload",
    body="bytes",
    answer="json",
)
_PACKAGE_VERSION_UNINSTALL = Operation(
    _package_version_uninstall,
    "package_version_uninstall",
    body="none",
    answer="json",
)


class Packages(Group):
    """`client.packages`: the operations core's document groups as `packages`."""

    def bundle_put(self, *, body):
        """Upload a raw component (`POST /bundles`, `bundle_put`).

        A `calimero:app` component, 16 MiB at most; only on a node started with `--allow-unsigned-bundles` or `--dev`. A WASM core module (SDK 0.12) is refused `400 UNSUPPORTED_BUNDLE`.

        **Who:** an installer (an account holder, or an unscoped API key that is not read-only).

        Args:
            body: the raw bytes

        Returns: BundleStored
        """
        return self._run(_BUNDLE_PUT, (), {}, body)

    def capabilities(self, *, package, version, service=UNSET):
        """A release's capabilities (`GET /packages/{package}/{version}/capabilities`, `package_capabilities`).

        What the release is and may do, read from its signed manifest and the ABI its service component embeds, before any app of it exists: `bundle` is the service WASM's hash, `outbound` the sorted prefixes it may call out to and `abi` the embedded `calimero:abi` verbatim (`null` when it embeds none). `destinations` is where an instance of it could send data, over the release and every app its `uses` would create with it (`members`, by path, each with its release, signer and own destinations), empty when no data leaves Calimero; both `null` while a release its `uses` would create is not installed here. `service` names the service whose card to read (default: the release's only one). A session bound to the package reads what its account does (every release of it recorded before releases were public or private). `404` for a release the caller may not see, `400 NO_SUCH_SERVICE` for an unknown service or no `service` on a release with several, `400 BAD_REQUEST` for an over-long `service`.

        **Who:** signed in (a session or an API key).

        Args:
            package: path
            version: path
            service: query

        Returns: CapabilityCard
        """
        return self._run(
            _PACKAGE_CAPABILITIES,
            (
                package,
                version,
            ),
            {"service": service},
            None,
        )

    def frontend(self, *, package, version, cursor=UNSET, limit=UNSET):
        """A release's frontend files (`GET /packages/{package}/{version}/frontend`, `package_frontend`).

        The files, by path and `limit` at a time, the node serves for the release's frontend (at `/{version}/{path}` on the package's origin), with each SHA-256 and size, and the entry. The node verified each against the publisher's signature at install; a client that attested this node checks the page it was served against this list, so a TLS terminator or a certificate holder cannot swap the page unseen. Public, as the files are. `404` for a release that ships no frontend or that the cluster does not hold.

        **Who:** anyone.

        Args:
            package: path
            version: path
            cursor: query
            limit: query

        Returns: FrontendDigests
        """
        return self._run(
            _PACKAGE_FRONTEND,
            (
                package,
                version,
            ),
            {"cursor": cursor, "limit": limit},
            None,
        )

    def get(self, *, package, cursor=UNSET, limit=UNSET):
        """One package (`GET /packages/{package}`, `package_get`).

        The versions the caller may see, oldest first and `limit` at a time; `404` when none.

        **Who:** signed in (a session or an API key).

        Args:
            package: path
            cursor: query
            limit: query

        Returns: Package
        """
        return self._run(
            _PACKAGE_GET, (package,), {"cursor": cursor, "limit": limit}, None
        )

    def handover(
        self, *, package, to, public_key, signature, to_public_key, to_signature
    ):
        """Hand a package to a new signing key (`POST /packages/{package}/handover`, `package_handover`).

        The current signing key's Ed25519 signature over the handover statement (`GET /packages/{package}/handover` has the generation) and the new key's (`toPublicKey`, `toSignature`: it holds the key it takes), carried by anyone who may install packages, or by an `APPROVE_RELEASES` holder of the organization that governs the package when one does (refused otherwise, like binding a key). Afterwards releases signed by `to` are accepted and the old key's are not, and the package's pinned instances keep taking its updates (crossing from the old key's releases to the new key's is red and needs the owner). Refused `403` unless the current key signed it, `409` when it names the current key, a key that is not a `did:key`, or the development key. The old key's organization keeps governing the package until it binds the new key, and no other organization may, whatever the old key is bound to later; refused `409` for a key bound to an organization other than the one governing the package (an ungoverned package included) and for a package the operator manages. A package takes any number of handovers. `409 FEATURE_NOT_ACTIVE` below cluster version 1.0.2.

        **Who:** signed in (a session or an API key).

        Args:
            package: path
            to: body `to`
            public_key: body `publicKey`
            signature: body `signature`
            to_public_key: body `toPublicKey`
            to_signature: body `toSignature`

        Returns: PackageHandover
        """
        return self._run(
            _PACKAGE_HANDOVER,
            (package,),
            {},
            {
                "to": to,
                "publicKey": public_key,
                "signature": signature,
                "toPublicKey": to_public_key,
                "toSignature": to_signature,
            },
        )

    def handover_state(self, *, package):
        """Who signs a package and what its next handover signs (`GET /packages/{package}/handover`, `package_handover_state`).

        For anyone who sees the package: the cluster's name, the package's current signing key (`did:key`) and the handover generation. The current key signs `calimero-package-handover/v1`, the cluster, the package, the current key, the new key and the generation, each on its own line.

        **Who:** signed in (a session or an API key).

        Args:
            package: path

        Returns: PackageHandover
        """
        return self._run(_PACKAGE_HANDOVER_STATE, (package,), {}, None)

    def install(self, *, package, version, org=UNSET):
        """Install a release from the registry (`POST /packages/install`, `package_install`).

        For the organization `org` names (the caller a member, else `404`), else the caller's only one (`400 ORG_REQUIRED` in several). A release the registry serves without its credential is public: everyone here uses it. Else it is fetched with the credential and the caller's account, and is private: only the members of the organizations it was installed for use it, and an install for another adds that one; installed for none (the caller is in none), only the accounts that install it use it. `404` when the registry serves it to neither; `403 ACCOUNT_NOT_LINKED` when the registry refuses the caller's account as linked to no Calimero Cloud developer (link it in Calimero Cloud, under node accounts).

        **Who:** an installer (an account holder, or an unscoped API key that is not read-only).

        Args:
            package: body `package`
            version: body `version`
            org: body `org`

        Returns: PackageInstalled
        """
        return self._run(
            _PACKAGE_INSTALL,
            (),
            {},
            {"package": package, "version": version, "org": org},
        )

    def list(self, *, cursor=UNSET, limit=UNSET):
        """Installed packages (`GET /packages`, `package_list`).

        Only the releases the caller may see. A private release's organizations are read from root's mirror of each organization on every node, one that holds a copy included, so the listing can trail a membership change by the mirror's lag.

        **Who:** signed in (a session or an API key).

        Args:
            cursor: query
            limit: query

        Returns: PackageList
        """
        return self._run(_PACKAGE_LIST, (), {"cursor": cursor, "limit": limit}, None)

    def origins_add(self, *, package, origin, rp_id=UNSET, served=UNSET, confirm=None):
        """Register a frontend origin (`POST /package-origins/{package}`, `origins_add`).

        By whoever manages the package, with a passkey step-up over the change, once the origin's domain publishes the TXT record `_calimero.{host}` = `calimero-origin=package:{package}` (a `localhost` name needs none; a development node asks for none). Answers the origin as registered (the one already there, when the same origin is registered again).

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            package: path
            origin: body `origin`
            rp_id: body `rpId`
            served: body `served`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: PackageOrigin
        """
        return self._run(
            _ORIGINS_ADD,
            (package,),
            {},
            {"origin": origin, "rpId": rp_id, "served": served},
            confirm=confirm,
        )

    def origins_list(self, *, package, cursor=UNSET, limit=UNSET):
        """A package's frontend origins (`GET /package-origins/{package}`, `origins_list`).

        The custom origins (and rp-ids) the package's manager registered for its frontend.

        **Who:** signed in (a session or an API key).

        Args:
            package: path
            cursor: query
            limit: query

        Returns: OriginList
        """
        return self._run(
            _ORIGINS_LIST, (package,), {"cursor": cursor, "limit": limit}, None
        )

    def origins_remove(self, *, package, origin, confirm=None):
        """Remove a frontend origin (`DELETE /package-origins/{package}`, `origins_remove`).

        **Who:** an account holder (a passkey session not bound to an app's frontend). **Step-up:** answers `412 CONFIRM_REQUIRED` first; send the same request again with `confirm`, a passkey assertion over `details.challenge`.

        Args:
            package: path
            origin: body `origin`
            confirm: a passkey for the step-up, a ready `confirm`, or False

        Returns: OriginRemoved
        """
        return self._run(
            _ORIGINS_REMOVE, (package,), {}, {"origin": origin}, confirm=confirm
        )

    def recipes(self, *, package, version):
        """A release's recipes (`GET /packages/{package}/{version}/recipes`, `package_recipes`).

        The recipes the release ships, by name: the SHA-256 `hash` and the `source` of each, as signed. They are never compiled or resolved at install, so one may name a module that is not installed. `404` for a release the caller may not see.

        **Who:** signed in (a session or an API key).

        Args:
            package: path
            version: path

        Returns: ReleaseRecipes
        """
        return self._run(
            _PACKAGE_RECIPES,
            (
                package,
                version,
            ),
            {},
            None,
        )

    def uninstall(self, *, package):
        """Uninstall a package (`DELETE /packages/{package}`, `package_uninstall`).

        Every version; refused while an app runs one.

        **Who:** an account holder (a passkey session not bound to an app's frontend).

        Args:
            package: path

        Returns: Uninstalled
        """
        return self._run(_PACKAGE_UNINSTALL, (package,), {}, None)

    def upload(self, *, org=UNSET, body):
        """Upload a signed release (`POST /packages`, `package_upload`).

        A signed `.mpk`, checked as an install from the registry is (signature, artifact digests, `minRuntimeVersion`, the package's pinned signer, every service compiles). Only with `--dev`; otherwise `403 UPLOADS_DISABLED`. An upload is private to the organization `org` names (the caller a member, else `404`), else the caller's only one: `400 ORG_REQUIRED` in several; in none, it is private to the accounts that install it.

        **Who:** an installer (an account holder, or an unscoped API key that is not read-only).

        Args:
            org: query
            body: the raw bytes

        Returns: PackageInstalled
        """
        return self._run(_PACKAGE_UPLOAD, (), {"org": org}, body)

    def version_uninstall(self, *, package, version):
        """Uninstall one version (`DELETE /packages/{package}/{version}`, `package_version_uninstall`).

        **Who:** an account holder (a passkey session not bound to an app's frontend).

        Args:
            package: path
            version: path

        Returns: Uninstalled
        """
        return self._run(
            _PACKAGE_VERSION_UNINSTALL,
            (
                package,
                version,
            ),
            {},
            None,
        )


_ATTESTATION = Operation(
    _attestation,
    "attestation",
    body="none",
    answer="json",
)
_HEALTH = Operation(
    _health,
    "health",
    body="none",
    answer="json",
)
_PUBLISHER_BINDING = Operation(
    _publisher_binding,
    "publisher_binding",
    body="none",
    answer="json",
)
_RELEASES_PUBLIC = Operation(
    _releases_public,
    "releases_public",
    body="none",
    answer="json",
)
_RESTORE_RECOVER_HOLDER = Operation(
    _restore_recover_holder,
    "restore_recover_holder",
    body=RestoreRecoverHolderBody,
    answer="json",
    operator=True,
)


class Public(Group):
    """`client.public`: the operations core's document groups as `public`."""

    def attestation(
        self, *, nonce, app=UNSET, app_hash=UNSET, purpose=UNSET, form=UNSET
    ):
        """The node's attestation (`GET /attestation`, `attestation`).

        In the clear. A TDX quote binding the node's transport key (or, with `purpose=receipts`, its receipt key and the governance; with `purpose=kms`, what it verified of its KMS; with `purpose=orchestrator`, the cluster identity this replica holds) to `nonce`; `app`/`appHash` bind an app's bundle hash: `app` only an app anyone may reach (public), any other answering `404` as an unknown id does, so it never says that a private app exists; `appHash` only the bundle of an app placed on this node, any other hash answering `404`, so a quote never binds a bundle the node does not run. A client checks it before it seals anything to the key. `form=interval` (without `purpose`) answers from the quote the node makes once a minute over its interval key, with `interval`: that key's signature over this nonce, so no quote is made for the request; a node with no current interval quote answers as without it. Otherwise the node makes one quote at a time and lets a few requests wait for it: past that `503 BUSY` with `Retry-After: 1`, ask again then.

        **Who:** anyone.

        Args:
            nonce: query
            app: query
            app_hash: query
            purpose: query
            form: query

        Returns: AttestationDoc
        """
        return self._run(
            _ATTESTATION,
            (),
            {
                "nonce": nonce,
                "app": app,
                "app_hash": app_hash,
                "purpose": Operation.enum(AttestationPurpose, purpose),
                "form": Operation.enum(AttestationForm, form),
            },
            None,
        )

    def health(self):
        """Node health (`GET /health`, `health`).

        In the clear. The node's id, the system group's leader (`null`: none known), its `merod` release, the newest cluster version it supports (`clusterVersion`) and the cluster's rollback epoch (`null` on a node without a rollback counter).

        **Who:** anyone.

        Returns: Health
        """
        return self._run(_HEALTH, (), {}, None)

    def publisher_binding(self, *, signer):
        """Whether a signing key is bound (`GET /publishers/{signer}`, `publisher_binding`).

        Whether a package signing key (`did:key`) is bound to an organization on this cluster (`bound`, never which), and its binding generation (`0`: never bound).

        **Who:** signed in (a session or an API key).

        Args:
            signer: path

        Returns: PublisherBinding
        """
        return self._run(_PUBLISHER_BINDING, (signer,), {}, None)

    def releases_public(self):
        """The cluster's releases (`GET /releases`, `releases_public`).

        The cluster's governance and the deadlines set on mero-tee releases, oldest release first: after `after` (RFC 3339; `afterSecs` Unix seconds) a scope that has not approved that release (or a newer one) starts no new work.

        **Who:** anyone.

        Returns: ClusterReleases
        """
        return self._run(_RELEASES_PUBLIC, (), {}, None)

    def restore_recover_holder(
        self, *, holder, slice_, apps=UNSET, code=UNSET, operator_proof=None
    ):
        """Bring an organization's or account's apps back from its recovery files (`POST /recover/holder`, `restore_recover_holder`).

        Sent by the holder's own device, over the sealed channel: its newest `holder` file (`slice`), each app's file and the code files, in the receiving node's `--recovery-dir` (or `--recover-from`) under `org-<id>/` or `account-<id>/`, each with the data key the holder opened from it with its backup key (hex). The cluster admits it with the operator's signature over `cluster / __recover_holder / { holder, slice, apps: [{ app, file, sha256 }] }` (`428` first, naming it). Where owners upgrade apps, and only for an organization, account, apps and passkeys the cluster does not hold; the receiving node seeds each app, which answers `409 APP_RESTORING` until its replicas hold it. People sign in again with the passkeys they had. A pinned app keeps its `lineage` (taken again from its release where the record lost it), and is refused `409 OUTSIDE_LINEAGE` where its package here has another publisher.

        **Who:** anyone. **Operator signature:** answers `428 OPERATOR_SIGNATURE_REQUIRED` first; send it again with `operatorProof`, the operator key's signature over `details.message` and its `nonce`.

        Args:
            holder: body `holder`
            slice_: body `slice`
            apps: body `apps`
            code: body `code`
            operator_proof: an operator seed (hex), a signer, a ready `operatorProof`, or False

        Returns: HolderRecovered
        """
        return self._run(
            _RESTORE_RECOVER_HOLDER,
            (),
            {},
            {"holder": holder, "slice": slice_, "apps": apps, "code": code},
            operator_proof=operator_proof,
        )


# The client's attribute for each group.
GROUPS = {
    "apps": Apps,
    "auth": Auth,
    "consent": Consent,
    "deployments": Deployments,
    "ops": Ops,
    "orgs": Orgs,
    "packages": Packages,
    "public": Public,
}
