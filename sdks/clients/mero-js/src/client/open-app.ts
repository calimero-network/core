/**
 * Opening an app from a deployment in one call: a stranger arrives on the
 * deployment's host, makes a passkey and lands in an instance of their own;
 * a returning person lands in theirs, or picks one of several.
 *
 * The flow ({@link CalimeroClient.openApp}) renders nothing. Each call
 * answers the step the page shows next ({@link OpenAppStep}): `open` (the
 * instance to show, its path already kept as `/w/{appId}`), `pick` (a
 * workspace picker), `needsAdmission` (a gate's step, then `retry`), `full`,
 * `cancelled` or `noDeployment`. Every step runs on the page's own host, so a
 * passkey made there keeps working: the flow never sends the person anywhere
 * else. A session opened on the package's frontend creates an instance of
 * that package itself, and the consent page would refuse a passkey made on
 * the app's page.
 *
 * Core's shapes: `GET /apps?package=` (`AppEntry`, read through every page)
 * and `POST /apps` with `{ package, deployment, name, newOrg }` (`AppCreated`).
 * See [Sessions and authority](https://calimero-network.github.io/core/protocol/sessions-and-authority/)
 * and [Registered origins](https://calimero-network.github.io/core/protocol/identities/#registered-origins).
 */

import { AdmissionRequired, CalimeroError, InstancesFull, PasskeyUnknownHere } from '../runtime/errors.js';
import type { CalimeroSession } from '../runtime/transport.js';
import type { PasskeyProvider, RegistrationJSON } from '../runtime/passkey.js';
import type { AppInfo, SignInOptions, SignUpOptions } from './calimero-client.js';

/** The path segment that keeps the chosen workspace: `…/w/{appId}`. */
const WORKSPACE_SEGMENT = /\/w\/([^/?#]+)/;

/**
 * The workspace (an instance's app id) `pathname` keeps, from its
 * `/w/{appId}` segment, or `null`. The node's `/app/{appId}/w/{appId}`
 * redirect lands on `/{version}/w/{appId}`, so the segment may follow a
 * version.
 */
export function workspaceFromPath(pathname: string): string | null {
  const match = WORKSPACE_SEGMENT.exec(pathname);
  if (!match) return null;
  try {
    return decodeURIComponent(match[1]);
  } catch {
    return null;
  }
}

/**
 * `pathname` keeping workspace `appId`: its `/w/{…}` segment replaced, or
 * `w/{appId}` added after it (`/1.0.0/` → `/1.0.0/w/{appId}`).
 */
export function withWorkspace(pathname: string, appId: string): string {
  const segment = `/w/${encodeURIComponent(appId)}`;
  if (WORKSPACE_SEGMENT.test(pathname)) return pathname.replace(WORKSPACE_SEGMENT, segment);
  return `${pathname.replace(/\/+$/, '')}${segment}`;
}

/**
 * Where a page sends the person to switch to workspace `appId`:
 * `/app/{appId}/w/{appId}` on the same host. The node's `/app/{appId}/`
 * serves the frontend of the release that instance runs and keeps only the
 * version, so the app id is repeated for the page to read back
 * ({@link workspaceFromPath}). `deployment` is kept as `?deployment=`, which
 * the redirect carries through.
 */
export function workspaceSwitchUrl(appId: string, options: { deployment?: string | null } = {}): string {
  const id = encodeURIComponent(appId);
  const query = options.deployment ? `?deployment=${encodeURIComponent(options.deployment)}` : '';
  return `/app/${id}/w/${id}${query}`;
}

/** One workspace a switcher lists: an instance of the package, with its name and organization. */
export interface Workspace {
  appId: string;
  name: string;
  /** The organization's id. */
  org: string;
  /** The organization's name, when {@link CalimeroClient.workspaces} could read it. */
  orgName?: string;
  /** The deployment the instance was created from, `null` for none. */
  deployment: string | null;
  /** The instance as `GET /apps` lists it. */
  app: AppInfo;
}

/** How {@link CalimeroClient.openApp} runs. */
export interface OpenAppOptions {
  /** The person's passkeys (in a browser, `browserPasskey()`). */
  passkey: PasskeyProvider;
  /** The package the page is the frontend of. Default: the one the page's manifest names ({@link CalimeroClient.package}). */
  package?: string;
  /**
   * The deployment new instances are created from, and the sign-up comes
   * through. Default: the page's ({@link CalimeroClient.deployment}). Without
   * one a person with no instance gets `noDeployment`.
   */
  deployment?: string | null;
  /**
   * `signIn` (a "Sign in" button, the default): try the passkey, and sign up
   * when the cluster does not know it ({@link PasskeyUnknownHere}).
   * `signUp` ("Get started"): make a passkey at once.
   */
  start?: 'signIn' | 'signUp';
  /** The account's name, for a sign-up. */
  name?: string;
  /** An invite token for the sign-up, where the cluster's policy asks for one. */
  invite?: string;
  /** The admission a gate signed, when it is known before the sign-up ({@link AdmissionRequired}). */
  admission?: string;
  /** The page's origin the ceremonies name ({@link SignInOptions.origin}). */
  origin?: string | null;
  /** Closes an open passkey prompt when it aborts. */
  signal?: AbortSignal;
  /** The instance created for a person who has none (`POST /apps`). */
  install?: {
    /** The instance's name (default: the package). */
    name?: string;
    /**
     * The new organization made with it (default: named as the instance).
     * `null` asks for none: the instance goes into the person's only
     * organization, or a new one when they are in none.
     */
    newOrg?: { name: string } | null;
    /** An organization the person is in, to put the instance in instead of a new one. */
    org?: string;
    /** `init` arguments for the new instance. */
    initArgs?: unknown;
  };
  /** The workspace to open when the person has it. Default: the page's `/w/{appId}` ({@link workspaceFromPath}). */
  workspace?: string;
  /** The page's URL. Default `location.href`. */
  href?: string;
  /**
   * Keep the opened workspace in the page's path (`/w/{appId}`, with
   * `history.replaceState`). Default `true` where there is a `history`.
   */
  keepInPath?: boolean;
}

/** What the page shows next, as {@link CalimeroClient.openApp} answers it. */
export type OpenAppStep =
  /** Show instance `appId`. `path` keeps it (`/w/{appId}`), already in the address bar unless `keepInPath` is `false`. */
  | { state: 'open'; appId: string; app: AppInfo | null; path: string; signedUp: boolean }
  /** Several instances: show a picker; `choose` opens one (and keeps it in the path). */
  | { state: 'pick'; apps: AppInfo[]; choose(appId: string): Extract<OpenAppStep, { state: 'open' }> }
  /**
   * The deployment takes new accounts only with a gate's admission, bound to
   * the new passkey (`registration`): run the gate's step, then `retry` with
   * its admission. Nothing was made.
   */
  | { state: 'needsAdmission'; error: AdmissionRequired; registration: RegistrationJSON; retry(admission: string): Promise<OpenAppStep> }
  /** The deployment holds as many instances as it may now: "full, try again later". */
  | { state: 'full'; error: InstancesFull }
  /** The person dismissed the passkey prompt (or, at a sign-in, had no passkey to offer). */
  | { state: 'cancelled'; step: 'signIn' | 'signUp' }
  /** No instance, and no deployment to create one from. */
  | { state: 'noDeployment' };

/** What the flow needs of the client (its methods, bound). */
export interface OpenAppHost {
  session: CalimeroSession | undefined;
  deployment: string | null;
  package: string | undefined;
  signIn(passkey: PasskeyProvider, options: SignInOptions): Promise<CalimeroSession>;
  signUpBegin(name: string, options: SignUpOptions): Promise<{ challengeId: string; options: Record<string, unknown> }>;
  signUpFinish(passkey: PasskeyProvider, challengeId: string, registration: RegistrationJSON, options: SignUpOptions): Promise<CalimeroSession>;
  listApps(pkg: string): Promise<AppInfo[]>;
  createApp(body: CreateAppBody): Promise<{ appId: string }>;
}

/** `POST /apps`'s body as the flow sends it. */
export interface CreateAppBody {
  package: string;
  deployment: string;
  name: string;
  org?: string;
  newOrg?: { name: string };
  initArgs?: unknown;
}

/** A `400` refusal of `POST /apps` with `code`. */
function refusedAs(error: unknown, code: string): boolean {
  return error instanceof CalimeroError && error.status === 400 && error.code === code;
}

/** A dismissed passkey prompt, as WebAuthn names one. */
function isDismissed(error: unknown): boolean {
  return error instanceof Error && error.name === 'NotAllowedError';
}

interface Page {
  href: string | undefined;
  history: { state: unknown; replaceState(state: unknown, unused: string, url?: string): void } | undefined;
}

function page(): Page {
  const g = globalThis as { location?: { href?: string }; history?: Page['history'] };
  return { href: g.location?.href, history: g.history };
}

/** The flow of {@link CalimeroClient.openApp}. */
export async function openApp(host: OpenAppHost, options: OpenAppOptions): Promise<OpenAppStep> {
  const pkg = options.package ?? host.package;
  if (!pkg) throw new Error('openApp needs the package: pass `package`, or connect with `connectHere` on a page the cluster serves');
  const deployment = options.deployment === undefined ? host.deployment : options.deployment;
  const here = page();
  const href = options.href ?? here.href;
  const hrefGiven = options.href !== undefined;
  const ceremony = { origin: options.origin, signal: options.signal };
  let signedUp = false;

  const opened = (appId: string, apps: AppInfo[]): Extract<OpenAppStep, { state: 'open' }> => {
    const url = href ? new URL(href) : null;
    const path = withWorkspace(url ? url.pathname : '/', appId);
    if (url && options.keepInPath !== false && !hrefGiven && here.history) {
      url.pathname = path;
      url.searchParams.delete('request_id');
      url.searchParams.delete('result');
      here.history.replaceState(here.history.state, '', `${url.pathname}${url.search}${url.hash}`);
    }
    return { state: 'open', appId, app: apps.find((a) => a.appId === appId) ?? null, path, signedUp };
  };

  const afterSignIn = async (): Promise<OpenAppStep> => {
    const apps = await host.listApps(pkg);
    const wanted = options.workspace ?? (href ? workspaceFromPath(new URL(href).pathname) : null);
    if (wanted && apps.some((a) => a.appId === wanted)) return opened(wanted, apps);
    if (apps.length === 1) return opened(apps[0].appId, apps);
    if (apps.length > 1) {
      return {
        state: 'pick',
        apps,
        choose: (appId: string) => {
          if (!apps.some((a) => a.appId === appId)) throw new Error(`${appId} is not one of the instances offered`);
          return opened(appId, apps);
        },
      };
    }
    return create();
  };

  // No instance yet: the session, bound to this package's frontend, creates one itself.
  const create = async (): Promise<OpenAppStep> => {
    if (!deployment) return { state: 'noDeployment' };
    const name = options.install?.name ?? pkg;
    const newOrg = options.install?.newOrg === undefined ? { name } : options.install.newOrg;
    const base: CreateAppBody = {
      package: pkg,
      deployment,
      name,
      ...(options.install?.initArgs === undefined ? {} : { initArgs: options.install.initArgs }),
    };
    const org = options.install?.org;
    const first: CreateAppBody = org ? { ...base, org } : newOrg ? { ...base, newOrg } : base;
    const send = async (body: CreateAppBody): Promise<OpenAppStep> => {
      const created = await host.createApp(body);
      return opened(created.appId, await host.listApps(pkg));
    };
    try {
      try {
        return await send(first);
      } catch (error) {
        // A standalone release makes an organization of its own: name none.
        if (first.org && refusedAs(error, 'STANDALONE_INSTANCE')) return await send(newOrg ? { ...base, newOrg } : base);
        // In several organizations and none named: a new one for the instance.
        if (!first.org && !first.newOrg && refusedAs(error, 'ORG_REQUIRED')) return await send({ ...base, newOrg: { name } });
        // A release whose instances go into an organization the person is in: their only one.
        if (first.newOrg && refusedAs(error, 'ORG_INSTANCE')) return await send(base);
        throw error;
      }
    } catch (error) {
      if (error instanceof InstancesFull) return { state: 'full', error };
      throw error;
    }
  };

  const signUp = async (): Promise<OpenAppStep> => {
    const signUpOptions: SignUpOptions = {
      ...ceremony,
      ...(options.invite ? { invite: options.invite } : {}),
      ...(deployment ? { deployment } : {}),
      ...(options.admission ? { admission: options.admission } : {}),
    };
    const begin = await host.signUpBegin(options.name ?? '', signUpOptions);
    let registration: RegistrationJSON;
    try {
      registration = await (options.signal
        ? options.passkey.create(begin.options, { signal: options.signal })
        : options.passkey.create(begin.options));
    } catch (error) {
      if (isDismissed(error)) return { state: 'cancelled', step: 'signUp' };
      throw error;
    }
    const finish = async (admission: string | undefined): Promise<OpenAppStep> => {
      try {
        await host.signUpFinish(options.passkey, begin.challengeId, registration, admission ? { ...signUpOptions, admission } : signUpOptions);
      } catch (error) {
        if (error instanceof AdmissionRequired) {
          return { state: 'needsAdmission', error, registration, retry: (next: string) => finish(next) };
        }
        throw error;
      }
      signedUp = true;
      return afterSignIn();
    };
    return finish(signUpOptions.admission);
  };

  if (host.session) return afterSignIn();
  if (options.start === 'signUp') return signUp();
  try {
    await host.signIn(options.passkey, ceremony);
  } catch (error) {
    if (error instanceof PasskeyUnknownHere) return signUp();
    if (isDismissed(error)) return { state: 'cancelled', step: 'signIn' };
    // `PasskeySiteRefused` and every other refusal reach the caller as they are: never retried.
    throw error;
  }
  return afterSignIn();
}
