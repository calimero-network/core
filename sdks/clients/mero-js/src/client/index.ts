// `CalimeroClient` and the helpers that go with it: the top layer. The client
// exposes the generated method groups (`client.orgs.get({ org })`, built in
// routes/ from generated/) on one runtime transport, and adds what no single
// route is: the passkey ceremonies (`signUp`, `signIn`, `addPasskey`, account
// recovery), the event streams, and the consent-page and
// approval flows (`approvals.ts`), with organization recovery keys
// (`recovery-key.ts`) and capability bits (`capabilities.ts`). It re-exports
// the runtime's errors, passkeys and directory, which callers of the client
// use. src/routes/index.ts describes the layering.

export { CalimeroClient, deployerKey, frontendManifest, pageDeployment, presenceState } from './calimero-client.js';
export { Updates, installConsent, updateBanner, updatePolicyConsent, updateSheetConsent, updatesPageConsent } from './updates.js';
export type {
  AvailableUpdate,
  InstallSubject,
  OpenUpdateOptions,
  OpenedUpdatePage,
  PolicyTarget,
  PolicyView,
  UpdateBannerState,
  UpdatePolicy,
  UpdateView,
  UpdatesHost,
} from './updates.js';
export { newVisitorSeed, publicLinkKey, Visitor } from './visitor.js';
export { ViewWatches } from './watches.js';
export type { BodyData, CallBodyOptions, MethodResult } from './call-body.js';
export { StreamError } from '../sealed/stream.js';
export type { StreamErrorCode } from '../sealed/stream.js';
export type { StreamedView, ViewStreamOptions } from './view-stream.js';
export type { WatchConnectionState, WatchEndReason, WatchHandle, WatchHost, WatchViewOptions } from './watches.js';
export { jobKeyBinding, jobRunAttestation, jobScratchBinding, reportMessage, verifyAppCluster, verifyJobAttestation, verifyJobReceipt, verifyJobReceiptSignature, verifyJobRuns, verifyReceiptKey } from './receipts.js';
export type { AttestedCluster, Delivered, FileRef, JobAttestationDoc, JobExpect, JobEvidence, JobOutput, JobReceipt, JobUsage, ReportFields, StepRunProof, ReceiptAnswer, ReceiptKeyDoc } from './receipts.js';
export { CLOUD_ENVIRONMENTS, DEFAULT_DIRECTORY, DirectoryError, cloudEnvironment } from '../runtime/directory.js';
export type { CloudEnvironment, CloudEnvironmentInfo, DirectoryFailure } from '../runtime/directory.js';
export {
  AppError,
  ArgsTooLarge,
  BadOrigin,
  CalimeroError,
  ClusterNotUpgraded,
  ConfirmCancelled,
  ConfirmPromptBlocked,
  ConfirmRequired,
  IdempotencyMismatch,
  LoginRequired,
  ConsentStale,
  FeatureNotActive,
  NotFound,
  NotServing,
  OriginNotRegistered,
  OriginTaken,
  PasskeyUnknownHere,
  AdmissionRequired,
  PasskeySiteRefused,
  AccountPageUnavailable,
  QuotaExceeded,
  RecoveryNotReady,
  ReleaseDeadlineError,
  RuntimeTooOld,
  SignUpRefused,
  TrapError,
  UnavailableError,
  WrongNode,
  WrongRecoveryCode,
  errorFrom,
} from '../runtime/errors.js';
export type { Committed, SignUpRefusal } from '../runtime/errors.js';
export type {
  AppInfo,
  AppTeam,
  AppTeams,
  DeadLetter,
  Deployer,
  FrontendManifest,
  PackageOrigin,
  OpeningSignInOptions,
  SignInOptions,
  AccountRecovery,
  SignUpOptions,
  SignUpPolicy,
  CallResult,
  CalimeroClientOptions,
  CalimeroConnectOptions,
  ConnectHereOptions,
  ConnectFallback,
  NodeEvent,
  CalimeroSession,
  PackageInfo,
  PackageSummary,
  RetryOptions,
  OrgInfo,
  OrgInvite,
  OrgMode,
  RecoveryTimes,
  PresenceEntry,
  ScopeAppsResult,
  ScopedAppTeam,
  TeamInfo,
  UpgradeRun,
  ViewResult,
} from './calimero-client.js';
export type { AppAbi, AppAbiMethod, AppMethodKind, PackageCapabilities } from './package-capabilities.js';
export { claimedRelease, fetchAttestedKey, freshCollateral, MOCK_QUOTE_HEADER, verifyNode } from '../runtime/attestation.js';
export type { AttestationDoc, NodePolicy, NodeReleasePolicy, NodeVerification } from '../runtime/attestation.js';
export { browserPasskey, b64url, fromB64url, passkeyConfirm } from '../runtime/passkey.js';
export {
  MAX_RECOVERY_NONCE_BYTES,
  RECOVERY_DOMAIN,
  newRecoverySeed,
  parseRecoverySeed,
  recoveryMessage,
  recoveryPublicKey,
  recoverySeedText,
  signRecovery,
} from './recovery-key.js';
export type {
  ConfirmCallback,
  ConfirmChallenge,
  PasskeyConfirmOptions,
  AssertionJSON,
  PasskeyCreateOptions,
  PasskeyGetOptions,
  PasskeyProvider,
  PasskeyUserVerification,
  RegistrationJSON,
} from '../runtime/passkey.js';
export { MAX_PAGE, allPages, pageParams, pageQuery, type PageOptions } from './paging.js';
export {
  CONSENT_STORAGE_KEY,
  RELEASE_VERIFIER,
  acceptInviteConsent,
  compareVersions,
  confirmationCode,
  consentReturn,
  createInviteConsent,
  createOrgConsent,
  createPublicLinkConsent,
  deleteOrgConsent,
  leaveOrgConsent,
  removeMemberConsent,
  removeMemberTeamsConsent,
  renameOrgConsent,
  revokeInviteConsent,
  revokePublicLinkConsent,
  setAllAppsConsent,
  setCapabilitiesConsent,
  setMemberRoleConsent,
  setMemberTeamsConsent,
  pendingApprovalsFrom,
  publisherBindingBytes,
  publisherBindingMessage,
  releaseConsent,
  releaseNotesUrl,
  stalledBy,
  upgradeConsent,
  verifyNodeUrl,
  verifyReleaseUrl,
  withdrawConsent,
  withoutConsentReturn,
} from './approvals.js';
export type {
  ActorKind,
  AppsReport,
  Authority,
  CapabilitiesConsentSubject,
  ConsentKind,
  ConsentOutcomes,
  ConsentRequest,
  ConsentResult,
  ConsentResultOf,
  ConsentScope,
  ConsentStarted,
  InviteConsentSubject,
  InviteRole,
  MemberTeamConsent,
  PublicLinkConsentSubject,
  OrgRole,
  TeamRole,
  OpenConsentOptions,
  ResumeConsentOptions,
  Governance,
  LatestBlocked,
  PendingApprovals,
  PendingRelease,
  PendingUpgrade,
  ReleaseDeadline,
  ReleaseRules,
  ReportScope,
  ReportedApp,
  ReportedBundle,
  RuntimeShortNode,
} from './approvals.js';
export { DEFAULT_ORG_CAPABILITIES, ORG_CAPABILITIES, orgCapabilities } from './capabilities.js';
export type { OrgCapability } from './capabilities.js';
export {
  ACCOUNT_PAGE_SEAL_INFO,
  ACCOUNT_PAGE_SEALED_VERSION,
  ACCOUNT_PAGE_STORAGE_KEY,
  accountPageReturn,
  newSealKey,
  openAccountPageBox,
  withoutAccountPageReturn,
} from './account-page.js';
export type {
  AccountPageRequest,
  AccountPageReturn,
  AccountPageSession,
  AccountPageStarted,
  OpenAccountPageOptions,
} from './account-page.js';
export {
  MOBILE_QUERY,
  POPUP_FEATURES,
  POPUP_NAME,
  POPUP_POLL_MS,
  POPUP_TIMEOUT_MS,
  withWorkspace,
  workspaceFromPath,
  workspaceSwitchUrl,
} from './open-app.js';
export type { OpenAppInstance, OpenAppOptions, OpenAppResult } from './open-app.js';
export { shrinkImage } from './shrink-image.js';
export type { ShrinkImageOptions } from './shrink-image.js';
