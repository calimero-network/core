/**
 * Client for Calimero 1.0, the confidential cloud: one app = one replicated log on
 * attested nodes; this client verifies the node, seals every request to it,
 * signs people in with passkeys and machines with API keys.
 *
 * ```ts
 * const cloud = new CalimeroClient({ baseUrl, policy: { release: { minReleaseVersion: '2.3.109' } } });
 * await cloud.signIn(browserPasskey());
 * const { result } = await cloud.call(appId, 'set', { key: 'a', value: '1' });
 * ```
 */

import { Visitor } from './visitor.js';
import {
  DEFAULT_RETRY,
  NodeTransport,
  directoryTransport,
  refusal,
  retryDelayMs,
  routePath,
  type CalimeroSession,
  type NodeEvent,
  type NodeVerificationState,
  type RetryOptions,
  type HttpMethod,
} from '../runtime/transport.js';
import { type NodePolicy, type NodeVerification } from '../runtime/attestation.js';
import { CLOUD_ENVIRONMENTS, cloudEnvironment, defaultCloudEnvironment, type CloudEnvironment } from '../runtime/directory.js';
import { CalimeroError, FeatureNotActive, LoginRequired, NotFound, OriginNotRegistered, WrongRecoveryCode } from '../runtime/errors.js';
import type { SessionHolder } from '../runtime/holder.js';
import { b64url, fromB64url, type PasskeyProvider } from '../runtime/passkey.js';
import { createRouteClient, type RouteClientOptions } from '../routes/route-client.js';
import type { MethodOptions } from '../routes/method.js';
import type { PackageCapabilities } from './package-capabilities.js';
import { createRoutes, type Routes } from '../generated/methods.js';
import { passkeyConfirm, type PasskeyConfirmOptions } from '../runtime/passkey.js';

import { callWithBody, type BodyData, type CallBodyOptions, type MethodResult } from './call-body.js';
import { viewStream, type StreamedView, type ViewStreamOptions } from './view-stream.js';
import { signRecovery } from './recovery-key.js';
import { Updates } from './updates.js';
import {
  ACCOUNT_PAGE_STORAGE_KEY,
  accountPageReturn,
  forgetSealKey,
  holdSealKey,
  newSealKey,
  openAccountPageBox,
  readOpened,
  sealKeyFor,
  withoutAccountPageReturn,
  type AccountPageRequest,
  type AccountPageReturn,
  type AccountPageStarted,
  type OpenAccountPageOptions,
  type StoredAccountPage,
} from './account-page.js';
import { ViewWatches, type WatchHandle, type WatchHost, type WatchViewOptions } from './watches.js';
import { allPages, pageParams, type PageOptions } from './paging.js';
import { verifyAppCluster, type AttestedCluster } from './receipts.js';
import {
  CONSENT_STORAGE_KEY,
  confirmationCode,
  pendingApprovalsFrom,
  withoutConsentReturn,
  type AppsReport,
  type ConsentRequest,
  type ConsentResult,
  type ConsentStarted,
  type OpenConsentOptions,
  type ResumeConsentOptions,
  type PendingApprovals,
} from './approvals.js';
import type { ApiAnswer, ApiSchema } from '../routes/types.js';
import { openApp, type OpenAppOptions, type OpenAppResult } from './open-app.js';

export {
  AppError,
  ArgsTooLarge,
  BadOrigin,
  CalimeroError,
  ConfirmCancelled,
  ConfirmPromptBlocked,
  ConfirmRequired,
  IdempotencyMismatch,
  LoginRequired,
  ConsentStale,
  FeatureNotActive,
  NotFound,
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

export type { CalimeroSession, NodeEvent };

export type CallResult = ApiAnswer<'intents'>;

export type ViewResult = ApiAnswer<'views'>;

/** An installed package and its releases. */
export type PackageInfo = ApiSchema<'Package'>;
export type PackageSummary = ApiSchema<'PackageSummary'>;

/** One app instance as `listApps` answers it. */

export type AppInfo = ApiSchema<'AppEntry'>;

/**
 * An organization-wide upgrade run, as `client.orgs.upgrade`, `client.orgs.upgradeStatus` and
 * `client.orgs.upgradeRetry` answer it (core's `UpgradeRun`).
 */
export type UpgradeRun = ApiSchema<'UpgradeRun'>;

/** One device present in an app (`publishPresence`); `state` hex, `null` once retracted. */
export type PresenceEntry = ApiAnswer<'presence_get'>['present'][number];

/**
 * `GET /orgs/{org}`: the organization as the caller sees it. Besides its
 * members, teams and metadata, who may approve its releases, the package
 * signing keys it publishes, and whether a passed release deadline has
 * stopped new work on its own set.
 */
export type OrgInfo = ApiSchema<'Org'>;

/**
 * How an organization holds its apps, derived from its app teams (core
 * `OrgMode`): `legacy` has none (its apps use organization access),
 * `standalone` has only open ones (everyone has every app), `shared` has a
 * closed one (each app lists who is in it).
 */
export type OrgMode = 'legacy' | 'standalone' | 'shared';

/** One app team, as `GET /orgs/{org}/app-teams` lists it (`client.orgs.appTeamList`). */
export type AppTeam = AppTeams['items'][number];

/** `GET /orgs/{org}/app-teams`: the organization's mode and its app teams. A guest sees only the app teams they are in. */
export type AppTeams = ApiAnswer<'app_team_list'>;

/** One package's app team after `client.orgs.appTeamsScope`. */
export type ScopedAppTeam = ApiAnswer<'app_teams_scope'>['teams'][number];

/** `POST /orgs/{org}/app-teams`: the organization's mode after, and each package's team. */
export type ScopeAppsResult = ApiAnswer<'app_teams_scope'>;

/** A pending organization invite, as `GET /orgs/{org}/invites` lists it (never its token). */
export type OrgInvite = ApiAnswer<'invite_list'>['items'][number];

/** `GET /orgs/{org}/teams/{team}` (`client.orgs.teamGet`). */
export type TeamInfo = ApiSchema<'TeamView'>;

/** When a recovery started and the earliest it may finish (Unix seconds). */
export interface RecoveryTimes {
  startedAt: number;
  readyAt: number;
}

/** One xcall that was never delivered (core's `DeadLetter`). */
export type DeadLetter = ApiSchema<'DeadLetter'>;

/**
 * An account or an organization, as a deployer, a deployment's owner or the
 * cluster's owner: `{ account: id }` or `{ org: id }`.
 */
export type Deployer = { account: string } | { org: string };

/** A deployer's key, as `GET /deployers` lists it and `DELETE /deployers/{key}` takes it. */
export function deployerKey(deployer: Deployer): string {
  return 'account' in deployer ? `account:${deployer.account}` : `org:${deployer.org}`;
}

/**
 * A package frontend's `/.well-known/calimero.json`: the package, its
 * releases, the deployments offering it and the cluster's API URLs.
 */
export interface FrontendManifest {
  package: string;
  /** The cluster that served the page (merod's `--cluster`); absent from nodes older than the release that added it. */
  cluster?: string;
  /** On a deployment's own host, that deployment's id; `null` on the package's host. */
  deployment?: string | null;
  versions: string[];
  deployments: Array<{ id: string; name: string; app: string; version: string }>;
  api: string[];
  /**
   * By release, the pages its signed manifest marks as ones other websites may
   * frame (`frontend.embed`, path patterns relative to the frontend root);
   * absent while no release marks any, and from older nodes.
   */
  embed?: Record<string, string[]>;
  /** The instance's id, when the file was read on its route (`/app/{app}/.well-known/calimero.json`). */
  app?: string;
  /**
   * On an instance's route, the websites that may frame the pages its release
   * marks; absent while none may (no website named, or its organization turned
   * embedding off).
   */
  embedSites?: string[];
}

/**
 * Read the `/.well-known/calimero.json` of the frontend at `origin` (by
 * default the page's own). Served in the clear by the frontend host, like the
 * page itself: for choosing a deployment and the API URL to connect to, never
 * for trust (the client attests the node it then talks to).
 */
export async function frontendManifest(origin?: string, fetcher: typeof fetch = fetch): Promise<FrontendManifest> {
  const base = origin ?? (globalThis as { location?: { origin?: string } }).location?.origin;
  if (!base) throw new Error('no page origin to read the frontend manifest from; pass `origin`');
  const response = await fetcher(new URL('/.well-known/calimero.json', base).toString());
  if (!response.ok) throw await refusal(response);
  const manifest = (await response.json()) as FrontendManifest;
  return { ...manifest, deployments: manifest.deployments ?? [] };
}

/**
 * The deployment a frontend page was opened for: the node serves
 * `/d/{deployment}/` by redirecting to `/{version}/…?deployment={id}`, so the
 * page creates its instances from that deployment
 * (`client.apps.create({ name, deployment, package })`). `null` when the page was
 * not opened through a deployment. `href` defaults to `window.location.href`.
 */
export function pageDeployment(href?: string): string | null {
  const at = href ?? (globalThis as { location?: { href?: string } }).location?.href;
  if (!at) return null;
  try {
    return new URL(at).searchParams.get('deployment') || null;
  } catch {
    return null;
  }
}

/** The hostname of `origin`, or `null` when it is not a URL. */
function safeHostname(origin: string): string | null {
  try {
    return new URL(origin).hostname;
  } catch {
    return null;
  }
}

/** A recovery of an account under way ([Account recovery](https://calimero-network.github.io/core/protocol/identities/#account-recovery)). */
export interface AccountRecovery {
  accountId: string;
  /** The new passkey the recovery adds when it finishes. */
  credentialId: string;
  /** When it started (Unix seconds). */
  startedAt: number;
  /** The earliest it may finish (Unix seconds): 72 hours after the start. */
  readyAt: number;
}

/** One web origin registered for a package (`GET /package-origins/{package}`). */
export type PackageOrigin = ApiAnswer<'origins_list'>['items'][number];

/**
 * Where a sign-up or sign-in says it runs. By default the page's origin
 * (`window.location.origin`) when it is not the origin of a node the client
 * talks to; nothing outside a browser. A string sends that origin; `null`
 * sends none (the cluster's own origins).
 */
export interface SignInOptions {
  origin?: string | null;
  /**
   * Closes an open passkey prompt when it aborts (a Cancel button): the
   * ceremony then rejects as a dismissed prompt does (`NotAllowedError`; in a
   * sign-up's confirmation, {@link ConfirmCancelled}). Given to the
   * {@link PasskeyProvider} as `signal`.
   */
  signal?: AbortSignal;
}

/** {@link SignInOptions} for a sign-in, and the apps its passkey approves opening. */
export interface OpeningSignInOptions extends SignInOptions {
  /**
   * The packages this session may open without another passkey prompt
   * ({@link CalimeroClient.openAccountRequest}): apps of the package signed
   * in to, or of its publisher. The passkey signs the list, so it needs a
   * client with a holder key. See
   * [Sessions that open other apps](https://calimero-network.github.io/core/protocol/identities/#sessions-that-open-other-apps).
   */
  opens?: string[];
}

/**
 * {@link SignInOptions} for a sign-up, and the invite it is made with: an
 * organization invite's token (the new account joins the organization at
 * the invite's role) or a cluster sign-up invite's. A cluster whose policy
 * is `invite` or `closed` (`client.deployments.signUpPublic`) needs one.
 */
export interface SignUpOptions extends SignInOptions {
  invite?: string;
}

/**
 * `GET /sign-up`: who may create an account on the cluster (core's sign-up
 * policy, read without a session), so a page can say "invite only" before
 * any passkey prompt.
 */
export type SignUpPolicy = ApiAnswer<'sign_up_public'>;

/** Bytes as lower-case hex. */
function toHex(bytes: Uint8Array): string {
  return Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
}

/**
 * A presence state as `POST /apps/{app}/presence` takes it: the bytes as
 * lower-case hex, or `null`, which retracts this device's entry
 * (`client.apps.presencePublish({ app, seq, state: presenceState(bytes) })`).
 */
export function presenceState(state: Uint8Array | null): string | null {
  return state === null ? null : toHex(state);
}

export { DEFAULT_RETRY, retryDelayMs };
export type { RetryOptions };

export interface CalimeroClientOptions {
  /** One node of the cluster: the one the client talks to first. */
  baseUrl: string;
  /**
   * Other nodes of the same cluster, in the order to move to them when a node
   * answers `421 WRONG_NODE` (its release may not serve this account), or stays
   * unavailable to a call or a view through all its retries. Each is attested
   * under the same `policy` before anything is sent to it. Without them a `421`
   * reaches the caller as {@link WrongNode}.
   */
  nodes?: string[];
  policy: NodePolicy;
  /** Fetch that carries attestation and envelopes. Defaults to global `fetch`. */
  fetch?: typeof fetch;
  /** How calls and views retry a 503 or a failed connection. */
  retry?: RetryOptions;
  /**
   * The device key a sign-in binds its session to ({@link SessionHolder}; in a
   * browser, {@link browserSessionHolder}): every refresh then carries its
   * proof, so a copied refresh token refreshes nothing, and the node keeps the
   * token 7 days rather than 30.
   */
  holder?: SessionHolder;
  /**
   * Send an app's calls to its leader once a node named it, when that answers faster than
   * through the node in use, which forwards them; the leader is attested under `policy` first.
   * Views always go to the node in use. Default `false`.
   */
  followLeaders?: boolean;
}

/** How {@link CalimeroClient.connect} reaches a Calimero Cloud cluster by name. */
export interface CalimeroConnectOptions {
  /** The cluster's name, e.g. `eu-shared-1`. */
  cluster: string;
  /** What every node must attest to before anything is sent to it. */
  policy: NodePolicy;
  /**
   * The node directory to ask. Default: `environment`'s
   * ({@link CLOUD_ENVIRONMENTS}), which is {@link DEFAULT_DIRECTORY} for production.
   */
  directory?: string;
  /**
   * Which Calimero Cloud the cluster is in, when `directory` is not given.
   * Default: the Cloud whose apps domain the page is on ({@link cloudEnvironment}),
   * `production` anywhere else (another host, Node).
   */
  environment?: CloudEnvironment;
  /** Try the nodes in this zone (e.g. `europe-west4-a`) first. */
  zone?: string;
  /** Fetch for the directory, attestation and envelopes. Defaults to global `fetch`. */
  fetch?: typeof fetch;
  /** How calls and views retry a 503 or a failed connection. */
  retry?: RetryOptions;
  /** Randomness for the weighted node order, in [0, 1). Defaults to `Math.random`. */
  random?: () => number;
  /** The device key sessions are bound to ({@link CalimeroClientOptions.holder}). */
  holder?: SessionHolder;
  /** Send calls to the app's leader while that is faster ({@link CalimeroClientOptions.followLeaders}). */
  followLeaders?: boolean;
}

/**
 * Where {@link CalimeroClient.connectHere} connects when the page was not
 * served by a cluster (Vercel, `localhost`, a native shell, Node): a cluster
 * by name, through its environment's directory, or fixed nodes.
 */
export type ConnectFallback =
  | Pick<CalimeroConnectOptions, 'cluster' | 'directory' | 'environment' | 'zone'>
  | Pick<CalimeroClientOptions, 'baseUrl' | 'nodes'>;

/** How {@link CalimeroClient.connectHere} finds the cluster the app runs on. */
export interface ConnectHereOptions {
  /**
   * What every node must attest to before anything is sent to it. It is the
   * app's own, never taken from where the page runs: choose it from your build
   * or from {@link cloudEnvironment}, the browser-checked hostname.
   */
  policy: NodePolicy;
  /** Where to connect when the page's origin serves no frontend manifest. Without it that throws. */
  fallback?: ConnectFallback;
  /** The page's origin, whose `/.well-known/calimero.json` is read. Default `location.origin`. */
  origin?: string;
  /** The page's URL, for its `?deployment=`. Default `location.href`. */
  href?: string;
  /** Fetch for the manifest, the directory, attestation and envelopes. Defaults to global `fetch`. */
  fetch?: typeof fetch;
  /** How calls and views retry a 503 or a failed connection. */
  retry?: RetryOptions;
  /** Randomness for a directory's weighted node order, in [0, 1). Defaults to `Math.random`. */
  random?: () => number;
  /** The device key sessions are bound to ({@link CalimeroClientOptions.holder}). */
  holder?: SessionHolder;
  /** Send calls to the app's leader while that is faster ({@link CalimeroClientOptions.followLeaders}). */
  followLeaders?: boolean;
}

/** The manifest of the frontend at `origin`, or `null` when that origin serves none (or answers anything else). */
async function servedManifest(origin: string, fetcher: typeof fetch): Promise<FrontendManifest | null> {
  try {
    const manifest = await frontendManifest(origin, fetcher);
    const usable = Array.isArray(manifest.api) && manifest.api.length > 0 && manifest.api.every((u) => typeof u === 'string');
    return usable ? manifest : null;
  } catch {
    return null;
  }
}

export class CalimeroClient {
  /**
   * The runtime every route of this client is sent through
   * (`@calimero-network/mero-js/runtime`): the attested, sealed channel to each
   * node, the credential and its refresh, the `412 CONFIRM_REQUIRED` step-up,
   * `503` retries and error mapping. A route layer of its own (one generated from
   * the node's OpenAPI document, say) sends through it and shares this
   * client's session.
   */
  readonly transport: NodeTransport;

  /**
   * The node's routes as methods, generated from core's OpenAPI document
   * (`src/generated/methods.ts`), one group per tag. Each takes one argument
   * object (path parameters, query and body fields merged) and answers the
   * route's payload; a refusal is thrown as the typed {@link CalimeroError}.
   * A step-up or an operator signature is answered by the client's `confirm`
   * / `operatorProof`, or the call's own (`{ confirm: passkeyConfirm(passkey) }`).
   *
   * `client.apps.call({ app, method, args })`, `client.orgs.get({ org })`,
   * `client.orgs.inviteCreate({ org, role }, { confirm })`.
   */
  readonly apps: Routes['apps'];
  /** Account, session, passkey and API-key routes: `client.auth.me()`. See {@link apps}. */
  readonly auth: Routes['auth'];
  /** The consent page's routes. See {@link apps}. */
  readonly consent: Routes['consent'];
  /** Operator routes (the ops token). See {@link apps}. */
  readonly ops: Routes['ops'];
  /** Organization, member, team and invite routes. See {@link apps}. */
  readonly orgs: Routes['orgs'];
  /** Routes anyone may read: attestation, health, releases, publisher bindings. See {@link apps}. */
  readonly public: Routes['public'];
  /** Package routes (`client.packages.install({ package, version })`). See {@link apps}. */
  readonly packages: Routes['packages'];
  /**
   * Deployment, deployer and sign-up routes (`client.deployments.create({ name, owner }, { confirm })`).
   * See {@link apps}.
   */
  readonly deployments: Routes['deployments'];

  /**
   * An instance's update as the node judges it (green or red, with a one-line `summary`), its
   * first approval, the node's update sheet and updates page, and update policies:
   * `client.updates.get(app)`, `client.updates.openSheet(app)`, `client.updates.policy.set(...)`.
   */
  readonly updates: Updates;

  /**
   * Live views: every app's watch stream, shared by {@link watchView}; `state(app)` and
   * `onState(listener)` tell how each stream's connection stands.
   */
  readonly watches: ViewWatches;

  /**
   * A client for the Calimero Cloud cluster named `cluster`: its node list read
   * from the public node directory, those in `zone` first, each group in
   * weighted-random order. The directory only picks which nodes to try: each is
   * attested under `policy` before anything is sent to it. Throws
   * {@link DirectoryError} when the directory names no usable node.
   *
   * The list is read again in the background after a failover, and at the
   * first request once the directory's `refreshAfterSeconds` has passed.
   */
  static async connect(options: CalimeroConnectOptions, challenges: RouteClientOptions = {}): Promise<CalimeroClient> {
    const directory = options.directory ?? CLOUD_ENVIRONMENTS[options.environment ?? defaultCloudEnvironment()].directory;
    const transport = await directoryTransport({ ...options, directory });
    transport.useHolder(options.holder);
    const client = new CalimeroClient(transport, challenges);
    client.placement = { cluster: options.cluster, deployment: null };
    return client;
  }

  /**
   * A client for the cluster the app runs on, found without naming it:
   *
   * 1. A page a cluster serves (its package's host, a deployment's host or a
   *    served custom domain, on any shared or dedicated cluster) reads its own
   *    `/.well-known/calimero.json` and connects to the `api` nodes listed
   *    there, with no directory. {@link cluster} is the one it names.
   * 2. Anywhere else (Vercel, `localhost`, Node), `fallback`: a cluster by
   *    name through its environment's directory, or fixed nodes.
   *
   * The manifest only says where the cluster is. Every node is attested under
   * `policy` before anything is sent to it, so a wrong manifest can only make
   * connecting fail. A page under a Calimero Cloud apps domain
   * ({@link cloudEnvironment}) never falls back: when its manifest cannot be
   * read, this throws.
   *
   * {@link deployment} is the deployment the page was opened for, from its
   * `?deployment=` ({@link pageDeployment}) or its deployment host's manifest.
   */
  static async connectHere(options: ConnectHereOptions, challenges: RouteClientOptions = {}): Promise<CalimeroClient> {
    const fetcher = options.fetch ?? ((input, init) => fetch(input, init));
    const page = globalThis as { location?: { origin?: string; href?: string } };
    const origin = options.origin ?? page.location?.origin;
    const fromPage = pageDeployment(options.href);
    const manifest = origin && /^https?:/.test(origin) ? await servedManifest(origin, fetcher) : null;
    const { retry } = options;
    if (manifest) {
      const [baseUrl, ...nodes] = manifest.api;
      const client = new CalimeroClient({ baseUrl, nodes, policy: options.policy, fetch: options.fetch, retry, holder: options.holder, followLeaders: options.followLeaders }, challenges);
      client.placement = { cluster: manifest.cluster, deployment: fromPage ?? manifest.deployment ?? null, package: manifest.package };
      return client;
    }
    const host = origin ? safeHostname(origin) : null;
    if (host && cloudEnvironment(host)) {
      throw new Error(`${origin} is a Calimero Cloud app host but served no usable /.well-known/calimero.json`);
    }
    const fallback = options.fallback;
    if (!fallback) {
      throw new Error(
        `${origin ?? 'this runtime'} is not a page a cluster serves; pass \`fallback\` ({ cluster } or { baseUrl }) to connect from here`,
      );
    }
    if ('baseUrl' in fallback) {
      const client = new CalimeroClient({ ...fallback, policy: options.policy, fetch: options.fetch, retry, holder: options.holder, followLeaders: options.followLeaders }, challenges);
      client.placement = { deployment: fromPage };
      return client;
    }
    const client = await CalimeroClient.connect(
      { ...fallback, policy: options.policy, fetch: options.fetch, retry, random: options.random, holder: options.holder, followLeaders: options.followLeaders },
      challenges,
    );
    client.placement = { cluster: fallback.cluster, deployment: fromPage };
    return client;
  }

  /** Where {@link connect} or {@link connectHere} found the cluster; empty for a client constructed directly. */
  private placement: { cluster?: string; deployment: string | null; package?: string } = { deployment: null };

  /**
   * The cluster's name, when known: the one {@link connect} was given, or the
   * one a served page's manifest names ({@link connectHere}). For display and
   * routing only; trust comes from attestation under the client's policy.
   */
  get cluster(): string | undefined {
    return this.placement.cluster;
  }

  /** The deployment the page was opened for ({@link connectHere}), or `null`. */
  get deployment(): string | null {
    return this.placement.deployment;
  }

  /** The package whose frontend served the page, from its manifest ({@link connectHere}); `undefined` elsewhere. */
  get package(): string | undefined {
    return this.placement.package;
  }

  /**
   * A client of the nodes `options` names, or one sending through an existing
   * `transport`. `challenges` answers the node's challenges for every
   * generated method a call's own options leave open (`confirm` a
   * `412 CONFIRM_REQUIRED`, `operatorProof` a `428 OPERATOR_SIGNATURE_REQUIRED`).
   */
  constructor(options: CalimeroClientOptions | NodeTransport, challenges: RouteClientOptions = {}) {
    this.transport = options instanceof NodeTransport ? options : new NodeTransport(options);
    const routes = createRoutes(createRouteClient(this.transport, challenges));
    this.apps = routes.apps;
    this.auth = routes.auth;
    this.consent = routes.consent;
    this.ops = routes.ops;
    this.orgs = routes.orgs;
    this.public = routes.public;
    this.packages = routes.packages;
    this.deployments = routes.deployments;
    this.updates = new Updates(this);
    this.watches = new ViewWatches(this as unknown as WatchHost);
  }

  /** A generated method's answer, as the type this class has always answered. */
  private as<T>(result: Promise<unknown>): Promise<T> {
    return result as Promise<T>;
  }

  /** The options that answer a `412 CONFIRM_REQUIRED` with `passkey`, when one is given. */
  private confirmWith(passkey: PasskeyProvider | undefined, options: PasskeyConfirmOptions = {}): MethodOptions | undefined {
    return passkey ? { confirm: passkeyConfirm(passkey, options) } : undefined;
  }

  /** The node requests go to now: `baseUrl`, until a `421 WRONG_NODE` or a failover moved the client on. */
  get nodeUrl(): string {
    return this.transport.nodeUrl;
  }

  /** Every node this client may use, in the order it moves through them. */
  get nodes(): string[] {
    return this.transport.nodes;
  }

  /** What the check of node `url` (from {@link nodes}; default: in use) established, or `undefined` before it first ran. */
  verification(url?: string): NodeVerificationState | undefined {
    return this.transport.verification(url);
  }

  /** Wait for the check requests wait for, starting it if needed, and answer its outcome (not thrown) without a request. */
  verify(url?: string): Promise<NodeVerificationState> {
    return this.transport.verify(url);
  }

  /** Authenticate every request with an API key. */
  useApiKey(key: string): void {
    this.transport.useApiKey(key);
  }

  /**
   * Call as an anonymous visitor through a public link (`link`: its token, from the link's
   * URL), with the visitor's own Ed25519 key (`seed`: 32 bytes, from {@link newVisitorSeed},
   * kept in local storage to stay the same visitor). Each request is signed fresh; only the
   * instance's `#[app::public]` methods answer. Answers the visitor (its `link` and
   * `publicKey`, how the app names it).
   */
  async useVisitor({ link, seed }: { link: string; seed: Uint8Array }): Promise<Visitor> {
    const visitor = await Visitor.create(link, seed);
    this.transport.useVisitor(() => visitor.bearer());
    return visitor;
  }

  useSession(session: CalimeroSession): void {
    this.transport.useSession(session);
  }

  get session(): CalimeroSession | undefined {
    return this.transport.session;
  }

  /** A JSON request through the transport, to an untyped path. */
  private json<T>(method: HttpMethod, path: string, body?: unknown): Promise<T> {
    return this.transport.json<T>(method, path, { body });
  }

  /** Attest `app` on node `url` (from {@link nodes}; default: in use): the record's `appHash` is the one the node bound. */
  attestApp(app: string, url?: string): Promise<NodeVerification> {
    return this.transport.attestApp(app, url);
  }

  /** The manifest facts and ABI of a package version (of `service`, for a multi-service release), for a signed-in caller. */
  packageCapabilities(pkg: string, version: string, options: { service?: string } = {}): Promise<PackageCapabilities> {
    return this.transport.json<PackageCapabilities>(
      'GET',
      routePath('packages/{package}/{version}/capabilities', { package: pkg, version }),
      { query: { service: options.service } },
    );
  }

  // ---------------------------------------------------------------- identity

  /**
   * Create an account with a new passkey, and sign in. The node then asks the
   * new passkey to sign the account it creates (`412 CONFIRM_REQUIRED`), so a
   * sign-up prompts twice: create, then sign. On a page whose origin is not
   * the cluster's ({@link SignInOptions}), the node makes the passkey for that
   * origin's relying party (the confirmation's `rpId` is that origin's too)
   * and binds the session to the package the origin is registered for; an
   * unregistered origin is refused with {@link OriginNotRegistered}.
   *
   * `invite` ({@link SignUpOptions}) goes on both halves and on the retry,
   * as the node judges it on each before it spends anything; a sign-up the
   * cluster's policy refuses, or an unknown, expired or used invite, is
   * {@link SignUpRefused} (from `begin`, before any passkey is made).
   */
  async signUp(passkey: PasskeyProvider, name: string, options: SignUpOptions = {}): Promise<CalimeroSession> {
    const origin = this.pageOrigin(options);
    const invite = options.invite ? { invite: options.invite } : {};
    const begin = await this.begin<{ challengeId: string; options: Record<string, unknown> }>(
      this.auth.registerBegin({ ...origin === undefined ? { name, ...invite } : { name, origin, ...invite } }),
      origin,
    );
    const signal = options.signal;
    const registration = await (signal ? passkey.create(begin.options, { signal }) : passkey.create(begin.options));
    // The node checks the sign-up's confirmation with the user present, not
    // verified (core `api.rs`: `rp(node)`, `require_uv: false`), as it made
    // the passkey with `preferred`: asking `required` here would refuse a
    // security key without a PIN after it has made the passkey, leaving a
    // passkey with no account. The document says so
    // (`x-calimero-user-verification: preferred`), and the generated method
    // asks the passkey for it.
    const finish = (holderKey: string | undefined) =>
      this.auth.registerFinish(
        { challengeId: begin.challengeId, registration, ...invite, ...(holderKey === undefined ? {} : { holderKey }) },
        this.confirmWith(passkey, { signal }),
      );
    const session = await this.held(finish);
    this.useSession(session);
    return session;
  }

  /**
   * Sign in with an existing passkey. On a page whose origin is not the
   * cluster's ({@link SignInOptions}), the assertion is made for that
   * origin's relying-party id, as the node answers it, and the session is
   * bound to the origin's package; an unregistered origin is refused with
   * {@link OriginNotRegistered}. A passkey this cluster does not know (made
   * on another cluster, or removed) is refused with {@link PasskeyUnknownHere}.
   * With `opens`, a cluster whose nodes do not all open apps yet makes the
   * session without: {@link openAccountRequest} then refuses.
   */
  async signIn(passkey: PasskeyProvider, options: OpeningSignInOptions = {}): Promise<CalimeroSession> {
    const origin = this.pageOrigin(options);
    const { opens = [] } = options;
    const from = origin === undefined ? {} : { origin };
    const plain = () =>
      this.held((holderKey) => this.auth.loginBegin({ ...from, ...(holderKey === undefined ? {} : { holderKey }) }));
    const begin = await this.begin<{
      challengeId: string;
      options: { challenge: string; rpId?: string; rp?: { id?: string } };
    }>(
      opens.length
        ? this.openingFirst(async (holderKey) => this.auth.loginBegin({ ...from, holderKey, opens }), plain)
        : plain(),
      origin,
    );
    const rpId = begin.options.rpId ?? begin.options.rp?.id ?? '';
    const challenge = fromB64url(begin.options.challenge);
    const assertion = await (options.signal
      ? passkey.get(challenge, rpId, undefined, { signal: options.signal })
      : passkey.get(challenge, rpId));
    const session = await this.auth.loginFinish({ challengeId: begin.challengeId, assertion });
    this.useSession(session);
    return session;
  }

  /** `opening`, and `plain` instead on a cluster whose nodes do not all open apps yet. */
  private async openingFirst<T>(opening: (holderKey: string) => Promise<T>, plain: () => Promise<T>): Promise<T> {
    const holder = this.transport.holder;
    if (!holder) throw new Error('a session that opens apps is bound to a holder key; give the client a `holder`');
    try {
      return await opening(await holder.publicKey());
    } catch (error) {
      if (error instanceof FeatureNotActive) return plain();
      throw error;
    }
  }

  /**
   * Send a ceremony step with the holder's key ({@link CalimeroClientOptions.holder}),
   * and without it to a cluster whose nodes do not all take one yet
   * (`409 FEATURE_NOT_ACTIVE`, refused before anything is spent): that session
   * is not bound, as on a client with no holder.
   */
  private async held<T>(send: (holderKey: string | undefined) => Promise<T>): Promise<T> {
    const holder = this.transport.holder;
    if (!holder) return send(undefined);
    try {
      return await send(await holder.publicKey());
    } catch (error) {
      if (error instanceof FeatureNotActive) return send(undefined);
      throw error;
    }
  }

  /** Bind the sessions signed in from now on to `holder` ({@link CalimeroClientOptions.holder}). */
  useHolder(holder: SessionHolder | undefined): void {
    this.transport.useHolder(holder);
  }

  /**
   * The origin a sign-up or sign-in sends: the one given, or the page's own
   * when it is not a node's origin; `undefined` for none.
   */
  private pageOrigin(options: SignInOptions): string | undefined {
    if (options.origin !== undefined) return options.origin ?? undefined;
    const page = (globalThis as { location?: { origin?: string } }).location?.origin;
    if (!page || page === 'null') return undefined;
    const nodes = new Set(
      this.transport.nodes.map((url) => {
        try {
          return new URL(url).origin;
        } catch {
          return url;
        }
      }),
    );
    return nodes.has(page) ? undefined : page;
  }

  /** POST a ceremony's `begin`, naming the page's `origin` in an {@link OriginNotRegistered} the node leaves it out of. */
  private async begin<T>(result: Promise<unknown>, origin: string | undefined): Promise<T> {
    try {
      return await this.as<T>(result);
    } catch (error) {
      if (error instanceof OriginNotRegistered && !error.origin && origin !== undefined) {
        throw new OriginNotRegistered(error.nodeMessage, { ...error.details, origin });
      }
      throw error;
    }
  }

  /**
   * Swap the refresh token for a new session, on whichever node the client
   * uses: any node of the cluster takes it. A refresh token is used once, so
   * calls made while one refresh is under way share it rather than sending the
   * same token again (which would revoke the session).
   */
  refresh(): Promise<CalimeroSession> {
    return this.transport.refresh();
  }

  /**
   * End this session. The client is signed out whether or not the node
   * answers: the revoke (`POST /auth/logout`) is attempted, and its failure
   * (the node unreachable, say) is thrown after the session is dropped, so a
   * caller can say the server may still hold it, but no request after this
   * one carries its token.
   */
  async signOut(): Promise<void> {
    await this.signingOut(this.auth.logout());
  }

  /**
   * End every session of the signed-in account, on every device, this one
   * too. Like {@link signOut}, this client is signed out even when the
   * request fails, and the failure is thrown.
   */
  async signOutEverywhere(): Promise<void> {
    await this.signingOut(this.auth.logoutAll());
  }

  private async signingOut(result: Promise<unknown>): Promise<void> {
    try {
      await result;
    } finally {
      this.transport.signOut();
    }
  }

  /**
   * Add another passkey (another device, `passkey`) to the signed-in account;
   * answers its credential id. The node asks for the approval of a passkey
   * the account already has (`412 CONFIRM_REQUIRED`, never the new one),
   * which `approver` gives.
   */
  async addPasskey(passkey: PasskeyProvider, approver: PasskeyProvider): Promise<string> {
    const begin = await this.as<{ challengeId: string; options: Record<string, unknown> }>(this.auth.passkeyAddBegin());
    const registration = await passkey.create(begin.options);
    const { credentialId } = await this.auth.passkeyAddFinish({ challengeId: begin.challengeId, registration }, this.confirmWith(approver));
    return credentialId;
  }

  // ---------------------------------------------------------------- account recovery
  //
  // ([Account recovery](https://calimero-network.github.io/core/protocol/identities/#account-recovery)): a recovery code, made with
  // a passkey and shown once, lets someone who lost every passkey register a
  // new one; it is added, and the account signed in, 72 hours later unless a
  // passkey the account still has cancels it first.

  /**
   * Signed out: start recovering the account `code` names. `passkey` makes a
   * new passkey for it (the browser's create prompt, user verified); the
   * node spends the code and keeps the passkey as pending. Nothing is added
   * and no session opens: finish with {@link finishAccountRecovery} at
   * `readyAt`. A code the cluster does not hold (mistyped, replaced or
   * spent) is {@link WrongRecoveryCode}; an account with a recovery already
   * under way `409 RECOVERY_PENDING`.
   */
  async startAccountRecovery(code: string, passkey: PasskeyProvider): Promise<AccountRecovery> {
    try {
      const begin = await this.as<{ challengeId: string; options: Record<string, unknown> }>(this.auth.accountRecoveryBegin({ code }));
      const registration = await passkey.create(begin.options);
      return await this.auth.accountRecoveryStart({ challengeId: begin.challengeId, code, registration });
    } catch (error) {
      if (error instanceof LoginRequired) throw new WrongRecoveryCode(error.message.replace(/^401 UNAUTHENTICATED: /, ''), error.details);
      throw error;
    }
  }

  /**
   * Signed out, once the delay passed: finish the recovery with the passkey
   * it registered (`passkey` signs the node's sign-in challenge). The passkey
   * joins the account, every other session of the account ends, and this
   * client is signed in. `accountId` (from the start) lets the node refuse
   * early and offer only that passkey; before `readyAt` it is
   * {@link RecoveryNotReady}, with no recovery under way {@link NotFound}.
   */
  async finishAccountRecovery(passkey: PasskeyProvider, accountId?: string): Promise<CalimeroSession> {
    const session = await this.auth.accountRecoveryFinish({ ...accountId ? { accountId } : {} }, this.confirmWith(passkey));
    this.useSession(session);
    return session;
  }

  // ---------------------------------------------------------------- apps

  /** The policy this client attests nodes under; a client without one verifies nothing. */
  private get attestationPolicy(): NodePolicy {
    const policy = this.transport.nodePolicy;
    if (!policy) throw new Error('this client has no attestation policy, so it cannot verify an attestation');
    return policy;
  }

  /**
   * Verify every replica of `app` under this client's policy: each one's quote binds its receipt key,
   * the cluster's governance, and its cluster and node id. Answers the attested receipt key per node
   * and the governance.
   */
  async verifyAppCluster(app: string): Promise<AttestedCluster> {
    return verifyAppCluster(this, app, this.attestationPolicy);
  }

  // ---------------------------------------------------------------- packages

  // ---------------------------------------------------------------- app instances

  /** Committed events from index `from`, then live, until `signal` aborts. */
  events(app: string, from = 0, signal?: AbortSignal): AsyncGenerator<NodeEvent> {
    return this.transport.events(routePath('apps/{app}/events', { app }), { query: { from }, signal });
  }

  /**
   * Watches view `view` of `app` (one marked `#[app::view(subscribable)]`): `onAnswer` gets
   * its answer at once, then each time what it read changes, at most once per `intervalMs`,
   * until `close()` or `signal`. Every watch of an app shares one stream, which reconnects
   * and re-adds its watches on its own.
   */
  watchView<T = unknown>(app: string, view: string, args: unknown, options: WatchViewOptions<T>): WatchHandle {
    return this.watches.watch<T>(app, view, args, options);
  }

  /**
   * Call `method` of app `app` with `data` as the request's byte body ({@link callWithBody});
   * `args` travel in a header.
   */
  callWithBody(app: string, method: string, args: unknown, data: BodyData, options?: CallBodyOptions): Promise<MethodResult> {
    return callWithBody(this.transport, app, method, args, data, options);
  }

  /**
   * Call the view `method` of app `app`, which answers byte parts, and yield them as they check
   * out ({@link viewStream}); the generator returns the size and SHA-256 once the stream ended whole.
   */
  viewStream(app: string, method: string, args: unknown, options?: ViewStreamOptions): AsyncGenerator<Uint8Array, StreamedView> {
    return viewStream(this.transport, app, method, args, options);
  }

  // ---------------------------------------------------------------- presence

  /**
   * Presence as a stream until `signal` aborts: a `snapshot` event (`data` the
   * entries present), then a `presence` event (`data` one entry) per change.
   */
  presenceStream(app: string, signal?: AbortSignal): AsyncGenerator<NodeEvent> {
    return this.transport.events(routePath('apps/{app}/presence/stream', { app }), { signal });
  }

  // ---------------------------------------------------------------- aliases

  // ---------------------------------------------------------------- organizations

  /**
   * Start handing `org` to the signed-in account with the recovery seed,
   * which signs here and never leaves this process. Finish with
   * `client.orgs.recoveryFinish` once `readyAt` has passed; until then the owner may
   * cancel. A wrong seed (or no organization, or none set) is a `403`.
   */
  async startRecovery(org: string, seed: Uint8Array): Promise<RecoveryTimes> {
    const account = (await this.auth.me()).accountId as string;
    const nonce = b64url(crypto.getRandomValues(new Uint8Array(16)));
    const signature = await signRecovery(seed, org, account, nonce);
    return this.orgs.recoveryStart({ org, nonce, signature });
  }

  // ---------------------------------------------------------------- approvals

  /** The report of a scope's apps (`GET /orgs/{org}/apps`, or with `org` `null` the account's own, `GET /auth/apps`), every page, with the apps of all of them in `apps`. */
  async appsReportAll(org: string | null): Promise<AppsReport> {
    const fetchPage = (page: PageOptions) =>
      org === null ? this.auth.accountApps(pageParams(page)) : this.orgs.apps({ org, ...pageParams(page) });
    let head: AppsReport | undefined;
    const items = await allPages(async (page) => {
      const answer = await fetchPage(page);
      head ??= answer;
      return answer;
    });
    return { ...(head as AppsReport), items, next: null };
  }

  /**
   * What waits for a decision in a scope (`org`, or the account's own apps
   * with `null`): mero-tee releases the cluster's nodes run that the scope has
   * not approved, apps with newer releases of their package, and whether a
   * passed deadline stops new work. Read over the sealed channel; act on an
   * item by sending the user to the consent page (`client.consent.pageCreate`,
   * `releaseConsent`, `upgradeConsent`).
   */
  async pendingApprovals(org: string | null = null): Promise<PendingApprovals> {
    const [report, rules] = await Promise.all([this.appsReportAll(org), this.public.releasesPublic()]);
    return pendingApprovalsFrom(report, rules);
  }

  /**
   * `client.consent.pageCreate`, then send the browser to the consent page
   * (`navigate`, by default `window.location.assign`). Pass `navigate` itself
   * or {@link OpenConsentOptions}, whose `confirm` runs first with the node's
   * answer so the app can show the person its `code`; when it answers `false`
   * the page is not opened. When the node sends a `code` that is not
   * {@link confirmationCode} of `requestId`, it throws `CalimeroError`
   * (`CONSENT_CODE_MISMATCH`) and does not navigate. Answers the request
   * once `navigate` returns (or `confirm` declines): with a popup
   * (`url => window.open(url)`), poll it with {@link waitForConsent}.
   * Before navigating it keeps `requestId` in `sessionStorage` (where there
   * is one), for {@link resumeConsent} when the page sends the person back.
   */
  async openConsentPage(
    request: ConsentRequest,
    navigateOrOptions: ((url: string) => void) | OpenConsentOptions = {},
  ): Promise<ConsentStarted> {
    const options = typeof navigateOrOptions === 'function' ? { navigate: navigateOrOptions } : navigateOrOptions;
    const navigate =
      options.navigate ??
      ((url: string) => {
        const w = (globalThis as { window?: { location: { assign(url: string): void } } }).window;
        if (!w) throw new Error('no window to open the consent page in; pass `navigate`');
        w.location.assign(url);
      });
    const started = await this.consent.pageCreate({ body: request });
    // The page is opened in this app's window (or a pop-up it owns): a `javascript:` or
    // `data:` URL would run in the app's origin, so only a web page is ever navigated to.
    if (!isWebUrl(started.url)) {
      throw new CalimeroError(200, 'CONSENT_BAD_URL', 'the consent page URL is not an http(s) URL', {
        requestId: started.requestId,
      });
    }
    if (started.code !== undefined) {
      const expected = await confirmationCode(started.requestId);
      if (started.code !== expected) {
        throw new CalimeroError(200, 'CONSENT_CODE_MISMATCH', 'the consent page code does not match the request', {
          requestId: started.requestId,
          code: started.code,
          expected,
        });
      }
    }
    if (options.confirm && !(await options.confirm(started))) return started;
    try {
      consentStorage()?.setItem(CONSENT_STORAGE_KEY, started.requestId);
    } catch {
      // No storage here: pass `requestId` to `resumeConsent`.
    }
    navigate(started.url);
    return started;
  }

  /**
   * Send the person to the node's account page to sign up or sign in
   * ([The account page](https://calimero-network.github.io/core/protocol/consent-page/#the-account-page)):
   * the passkey is made and used there, on the node's own origin, so it is the
   * account's and also approves on the consent page; a passkey made on the
   * app's own page never does. Needs a holder ({@link CalimeroClientOptions.holder}):
   * the session is bound to it. A fresh one-time seal key is made, the
   * request (`POST /account/requests`, `deployments.accountPageCreate`) names
   * it and the holder's key, and the page is opened with `navigate` (by
   * default `window.location.assign`; a popup: `url => window.open(url)`).
   * The request id and the seal key are kept in this tab (`sessionStorage`,
   * and memory for a popup's return) for {@link finishAccountPage}. A node
   * without the page answers `404` (`NotFound`): fall back to signing in
   * here. Answers the node's answer.
   */
  async openAccountPage(
    request: AccountPageRequest,
    navigateOrOptions: ((url: string) => void) | OpenAccountPageOptions = {},
  ): Promise<AccountPageStarted> {
    const options = typeof navigateOrOptions === 'function' ? { navigate: navigateOrOptions } : navigateOrOptions;
    const holder = this.transport.holder;
    if (!holder) throw new Error('the account page binds the session to a holder key; give the client a `holder`');
    const navigate =
      options.navigate ??
      ((url: string) => {
        const w = (globalThis as { window?: { location: { assign(url: string): void } } }).window;
        if (!w) throw new Error('no window to open the account page in; pass `navigate`');
        w.location.assign(url);
      });
    const seal = await newSealKey();
    const started = await this.deployments.accountPageCreate({
      ...request,
      holderKey: await holder.publicKey(),
      sealKey: seal.publicKey,
    });
    // Opened in this app's window (or its pop-up): only a web page is ever navigated to.
    if (!isWebUrl(started.url)) {
      throw new CalimeroError(200, 'ACCOUNT_PAGE_BAD_URL', 'the account page URL is not an http(s) URL', {
        requestId: started.requestId,
      });
    }
    holdSealKey(started.requestId, seal.privateKey);
    try {
      const stored: StoredAccountPage = {
        requestId: started.requestId,
        sealKey: await crypto.subtle.exportKey('jwk', seal.privateKey),
      };
      consentStorage()?.setItem(ACCOUNT_PAGE_STORAGE_KEY, JSON.stringify(stored));
    } catch {
      // No storage here: a redirect cannot come back to this request; a popup still can.
    }
    navigate(started.url);
    return started;
  }

  /**
   * Open the app that made the account request `requestId` (its own
   * {@link openAccountPage}, `mode: 'signIn'`), from a session whose sign-in
   * approved it ({@link OpeningSignInOptions.opens}): no page, no prompt. Send
   * the person to the answer's `redirect`; the app reads its session there with
   * {@link finishAccountPage}, and this client never sees it. Check that the
   * `redirect` is on the app's origin before going there. Refused with `403
   * APP_NOT_APPROVED` when the session may not; the request is then used up,
   * and the app signs the person in itself.
   */
  async openAccountRequest(requestId: string): Promise<ApiAnswer<'account_page_open_app'>> {
    const holder = this.transport.holder;
    if (!this.session || !holder) throw new Error('opening an app needs a signed-in session bound to a `holder`');
    // Swapped here first when it is past its hour: a superseded token would end the session.
    const { refreshToken } = await this.transport.refresh();
    return this.deployments.accountPageOpenApp({
      request: requestId,
      refreshToken,
      holderProof: await holder.prove(refreshToken),
    });
  }

  /** Stop this session opening apps; what it opened stays signed in. A new sign-in may approve them again. */
  async stopOpeningApps(): Promise<CalimeroSession> {
    const { session } = this;
    const holder = this.transport.holder;
    if (!session || !holder) throw new Error('only a signed-in session bound to a `holder` opens apps');
    const { refreshToken } = session;
    const next = await this.auth.refresh({ refreshToken, holderProof: await holder.prove(refreshToken), opens: [] });
    this.useSession(next);
    return next;
  }

  /**
   * On the page the account page sent the person back to
   * (`returnTo#state=…&box=…`, or `&cancelled=1`): open the sealed session
   * with the seal key {@link openAccountPage} kept, and use it, as `signUp`
   * does. `null` when the URL carries no return. With the default `href`
   * (`location.href`) the fragment is then removed with `history.replaceState`.
   *
   * Throws `CalimeroError`:
   * - `ACCOUNT_PAGE_NOT_STARTED`: the URL names a request this tab did not start;
   * - `ACCOUNT_PAGE_UNREADABLE`: the box does not open with this tab's key for
   *   that request, or is not a session this client reads. Do not act on it.
   */
  async finishAccountPage(options: { href?: string } = {}): Promise<AccountPageReturn | null> {
    const g = globalThis as {
      location?: { href: string };
      history?: { state: unknown; replaceState(state: unknown, unused: string, url?: string): void };
    };
    const href = options.href ?? g.location?.href;
    if (href === undefined) throw new Error('no page to read the account page return from; pass `href`');
    const returned = accountPageReturn(href);
    if (!returned) return null;
    if (options.href === undefined && g.history) g.history.replaceState(g.history.state, '', withoutAccountPageReturn(href));
    let stored: StoredAccountPage | undefined;
    try {
      const raw = consentStorage()?.getItem(ACCOUNT_PAGE_STORAGE_KEY);
      stored = raw ? (JSON.parse(raw) as StoredAccountPage) : undefined;
    } catch {
      stored = undefined;
    }
    const { requestId } = returned;
    const key = await sealKeyFor(requestId, stored);
    if (!key) {
      throw new CalimeroError(200, 'ACCOUNT_PAGE_NOT_STARTED', 'this page started no such account request', { requestId });
    }
    const forget = () => {
      forgetSealKey(requestId);
      try {
        if (stored?.requestId === requestId) consentStorage()?.removeItem(ACCOUNT_PAGE_STORAGE_KEY);
      } catch {
        // Nothing kept.
      }
    };
    if ('cancelled' in returned) {
      forget();
      return { status: 'cancelled', requestId };
    }
    let opened: Extract<AccountPageReturn, { status: 'signedIn' }>;
    try {
      opened = readOpened(await openAccountPageBox(key, requestId, returned.box));
    } catch (e) {
      throw new CalimeroError(200, 'ACCOUNT_PAGE_UNREADABLE', 'the account page answer does not open with this page\'s key', {
        requestId,
        reason: e instanceof Error ? e.message : String(e),
      });
    }
    forget();
    this.useSession(opened.session);
    return opened;
  }

  /**
   * Open the web app this page is the frontend of, in one call: sign the
   * person in (or up) on the node's own account page
   * ({@link openAccountPage}; a popup on desktop, a redirect on a touch-first
   * device or where the popup is blocked), read their instances of the
   * package (`GET /apps?package=`, every page), and when they have none, make
   * one from the deployment on the consent page's install sheet
   * (`install { package, deployment, name, newOrg }`), approved with the
   * account's passkey. Needs a holder ({@link CalimeroClientOptions.holder}).
   *
   * Call it from the click that starts it, and again when the page loads:
   * after a redirect it answers `redirecting`, and on the page the person
   * comes back to it reads the account page's or consent page's return and
   * goes on. Throws {@link AccountPageUnavailable} against a node without the
   * account page. See {@link OpenAppResult}.
   */
  openApp(options: OpenAppOptions = {}): Promise<OpenAppResult> {
    return openApp(
      {
        session: () => this.session,
        package: this.package,
        deployment: this.deployment,
        openAccountPage: (request, navigate) => this.openAccountPage(request, { navigate }),
        finishAccountPage: (href) => this.finishAccountPage(href === undefined ? {} : { href }),
        openConsentPage: (request, navigate) => this.openConsentPage(request, { navigate }),
        resumeConsent: (o) => this.resumeConsent(o),
        listApps: (pkg) => allPages((page) => this.apps.list({ package: pkg, ...pageParams(page) })),
      },
      options,
    );
  }

  /**
   * On the page the consent page sent the person back to
   * (`returnTo?request_id=…&result=…`): the decision on the request this page
   * started, read from the node (`GET /consent/{id}/result`), never from the
   * URL. `null` when the URL carries no `request_id`. The request is
   * `options.requestId`, or the one {@link openConsentPage} stored in this
   * tab; with the default `href` (`location.href`) the parameters are then
   * removed with `history.replaceState`, and the stored id once decided.
   *
   * Throws `CalimeroError`:
   * - `CONSENT_NOT_STARTED`: the URL names a request, and this page started none;
   * - `CONSENT_REQUEST_MISMATCH`: the URL names another request than this page's;
   * - `CONSENT_NOT_DECIDED`: this page's request is still pending although the
   *   page sent the person back, a sign that another request was approved on a
   *   page that was not the node's. Do not act on it;
   * - `CONSENT_REPLACED`: the node no longer knows this page's request (`404`):
   *   an account has one undecided request per node, and a newer one replaced
   *   it, possibly on a page that was not the node's. Do not act on it either.
   *
   * The URL's `result` is never trusted: the answer's `status` is the node's.
   * An approval's `outcome` (`orgId`, an invite's `token`, the `org` joined) is
   * in the answer, typed by `kind`.
   */
  async resumeConsent(options: ResumeConsentOptions = {}): Promise<ConsentResult | null> {
    const g = globalThis as {
      location?: { href: string };
      history?: { state: unknown; replaceState(state: unknown, unused: string, url?: string): void };
    };
    const href = options.href ?? g.location?.href;
    if (href === undefined) throw new Error('no page to read the consent return from; pass `href`');
    const url = new URL(href);
    const returned = url.searchParams.get('request_id');
    if (!returned) return null;
    if (options.href === undefined && g.history) g.history.replaceState(g.history.state, '', withoutConsentReturn(url));

    let ownId = options.requestId;
    if (ownId === undefined) {
      try {
        ownId = consentStorage()?.getItem(CONSENT_STORAGE_KEY) ?? undefined;
      } catch {
        ownId = undefined;
      }
    }
    if (!ownId) {
      throw new CalimeroError(200, 'CONSENT_NOT_STARTED', 'this page started no consent request', { returned });
    }
    if (returned !== ownId) {
      throw new CalimeroError(200, 'CONSENT_REQUEST_MISMATCH', 'the consent page returned another request than this page started', {
        requestId: ownId,
        returned,
      });
    }
    let result: ConsentResult;
    try {
      result = (await this.consent.pageResult({ request: ownId })) as ConsentResult;
    } catch (e) {
      // One undecided request per account per node: a newer one replaced
      // this page's, which then answers 404, perhaps swapped on a forged page.
      if (e instanceof NotFound) {
        forgetConsent(ownId);
        throw new CalimeroError(404, 'CONSENT_REPLACED', "this page's consent request was replaced by a newer one", {
          requestId: ownId,
        });
      }
      throw e;
    }
    if (result.requestId !== ownId) {
      throw new CalimeroError(200, 'CONSENT_REQUEST_MISMATCH', 'the node answered another request', { requestId: ownId, returned: result.requestId });
    }
    if (result.status === 'pending') {
      throw new CalimeroError(200, 'CONSENT_NOT_DECIDED', 'the consent page returned, but this request is still pending', {
        requestId: ownId,
      });
    }
    forgetConsent(ownId);
    return result;
  }

  /**
   * Poll `client.consent.pageResult` until the request is decided, every
   * `intervalMs` (2 s), until `signal` aborts or `expiresAt` (Unix seconds)
   * passes, when it answers the last `pending` result.
   */
  async waitForConsent(
    requestId: string,
    options: { intervalMs?: number; signal?: AbortSignal; expiresAt?: number } = {},
  ): Promise<ConsentResult> {
    const interval = options.intervalMs ?? 2000;
    for (;;) {
      const result = (await this.consent.pageResult({ request: requestId })) as ConsentResult;
      if (result.status !== 'pending') return result;
      if (options.signal?.aborted) return result;
      if (options.expiresAt !== undefined && Date.now() / 1000 >= options.expiresAt) return result;
      await new Promise((resolve) => setTimeout(resolve, interval));
    }
  }

  // ---------------------------------------------------------------- operator

  // ---------------------------------------------------------------- app teams

  // ---------------------------------------------------------------- package origins

  // ---------------------------------------------------------------- deployers

  // ---------------------------------------------------------------- deployments

}

/** This page's `sessionStorage`, where there is one (a sandboxed frame or a turned-off store throws). */
/** Whether `url` parses as an absolute `http:` or `https:` URL. */
function isWebUrl(url: unknown): boolean {
  try {
    const { protocol } = new URL(String(url));
    return protocol === 'https:' || protocol === 'http:';
  } catch {
    return false;
  }
}

function consentStorage(): Pick<Storage, 'getItem' | 'setItem' | 'removeItem'> | undefined {
  try {
    return (globalThis as { sessionStorage?: Storage }).sessionStorage;
  } catch {
    return undefined;
  }
}

/** Drop the stored consent request id, when it is `requestId`. */
function forgetConsent(requestId: string): void {
  try {
    const store = consentStorage();
    if (store?.getItem(CONSENT_STORAGE_KEY) === requestId) store.removeItem(CONSENT_STORAGE_KEY);
  } catch {
    // nothing to clear
  }
}
