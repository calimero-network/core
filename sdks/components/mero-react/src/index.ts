/**
 * mero-react: React bindings for the Calimero 1.0 client (mero-js
 * `CalimeroClient`).
 *
 * @packageDocumentation
 */

// Component styles: bundled and injected as a <style> at runtime by tsup
// (`injectStyle: true`), so consumers need no CSS import.
import './components/styles.css';

// Provider
export { MeroProvider, useMero, MeroContext } from './context';
export type { MeroProviderProps } from './context';
export type { MeroContextValue, MeroProviderConfig } from './types';
export { resolvePolicy, reportSessions, SessionReportingClient } from './client';
export type { PolicyOptions } from './client';

// Errors
export { describeError, isLoginRequired } from './errors';
export type { Failure, FailureKind } from './errors';

// Hooks
export * from './hooks';

// Components
export { ConnectButton, LoginModal, CalimeroLogo, WorkspaceSwitcher, shortAccount } from './components';
export type {
  ConnectButtonProps,
  LoginModalProps,
  LoginModalTab,
  CalimeroLogoProps,
  WorkspaceSwitcherProps,
  WorkspaceSwitcherLabels,
} from './components';

// Create workspace
export {
  CreateWorkspaceDialog,
  WorkspaceReview,
  ConsentPopupReturn,
  CONSENT_RETURN_MESSAGE,
  useCreateWorkspace,
  useCreateWorkspaceResume,
  clusterName,
} from './create-workspace';
export type {
  CreateWorkspaceDialogProps,
  CreateWorkspaceLabels,
  WorkspaceReviewProps,
  CreatedWorkspace,
  CreatePhase,
  UseCreateWorkspaceOptions,
  ReviewRelease,
  UnreleasedApp,
} from './create-workspace';

// Updates
export { UpdateBanner, useUpdate } from './updates';
export type { UpdateBannerLabels, UpdateBannerProps, UseUpdateResult } from './updates';

// Invite
export { InviteDialog, AcceptInviteDialog, describeCapabilities } from './invite';
export type { InviteDialogProps, InviteLabels, AcceptInviteDialogProps, AcceptInviteLabels, JoinedInvite, CreatedInvite, InviteRole } from './invite';

// Theme
export { MERO_CSS_VARS, cssVar, defaultMeroTheme, resolveMeroTheme, themeToCssVars } from './theme';
export type { MeroTheme, ResolvedMeroTheme } from './theme';

// Storage
export {
  localStorageSessionStore,
  memorySessionStore,
  getNodeUrl,
  setNodeUrl,
  clearNodeUrl,
  getCluster,
  setCluster,
  clearCluster,
  getAppId,
  setAppId,
  clearAppId,
  clearAllStorage,
} from './storage';
export type { SessionStore } from './storage';

// mero-js, so apps need one import: CalimeroClient, the typed errors
// (AppError, ConfirmRequired, WrongNode, DirectoryError, ...), browserPasskey,
// the consent request builders (releaseConsent, upgradeConsent, consentReturn),
// confirmationCode, ORG_CAPABILITIES, DEFAULT_DIRECTORY.
// mero-react's own `Codec` (presence) wins over the export * below.
export * from '@calimero-network/mero-js';
