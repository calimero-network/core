// The mero-js runtime (`@calimero-network/mero-js/runtime`): everything a
// route layer sends through, and nothing that is a route.
//
// `Transport.request(method, path, options)` reaches one node route over the
// attested, sealed channel with the credential held now; the runtime handles
// attestation, sealing, the session and its refresh, `421 WRONG_NODE` moves,
// `503` retries, the `412 CONFIRM_REQUIRED` passkey step-up, error mapping and
// server-sent events. Its pieces live here too: the node's attestation
// (`attestation.ts`), the node directory (`directory.ts`), passkeys
// (`passkey.ts`) and the typed refusals (`errors.ts`). This is the bottom layer:
// it imports nothing from routes/, generated/ or client/. The route layer on
// top (src/routes/index.ts describes the layering) sends through
// `NodeTransport.exchange`; `client.transport` is a `CalimeroClient`'s runtime.

export {
  DEFAULT_RETRY,
  HOLDERS_HEADER,
  LEADER_HEADER,
  MAX_FOLLOWED_METHODS,
  MAX_HOLDER_HINTS,
  MAX_LEADER_HINTS,
  PROBE_EVERY,
  NodeTransport,
  directoryTransport,
  LeaderRoute,
  leaderCall,
  newIdempotencyKey,
  queryString,
  refusal,
  resendable,
  safeToResend,
  subjectOf,
  retryDelayMs,
  routePath,
  sseFrames,
} from './transport.js';
export type {
  CalimeroSession,
  NodeEvent,
  RetryOptions,
  DirectorySource,
  HttpMethod,
  NodeTransportOptions,
  NodeVerificationState,
  QueryValue,
  RequestOptions,
  Transport,
} from './transport.js';

// Attestation: what a node must prove before anything is sealed to it.
export { claimedRelease, fetchAttestedKey, freshCollateral, MOCK_QUOTE_HEADER, verifyNode } from './attestation.js';
export type { AttestationDoc, NodePolicy, NodeReleasePolicy, NodeVerification } from './attestation.js';

// The node directory a cluster's node list is read from.
export { CLOUD_ENVIRONMENTS, DEFAULT_DIRECTORY, DirectoryError, cloudEnvironment } from './directory.js';
export type { CloudEnvironment, CloudEnvironmentInfo, DirectoryFailure } from './directory.js';

// The device key a session is bound to, so a copied refresh token refreshes nothing.
export {
  browserSessionHolder,
  forgetSessionHolder,
  generateHolderKeyPair,
  holderFromKeyPair,
  holderMessage,
} from './holder.js';
export type { HolderKeyStoreOptions, HolderProof, SessionHolder } from './holder.js';

// Passkeys (WebAuthn) for the step-up and the ceremonies.
export { browserPasskey, b64url, fromB64url, passkeyConfirm } from './passkey.js';
export type {
  AssertionJSON,
  ConfirmCallback,
  ConfirmChallenge,
  PasskeyConfirmOptions,
  PasskeyCreateOptions,
  PasskeyGetOptions,
  PasskeyProvider,
  PasskeyUserVerification,
  RegistrationJSON,
} from './passkey.js';

// A refusal as a typed error.
export * from './errors.js';

// The sealed channel and the quote and release checks under it.
export * from '../sealed/index.js';
