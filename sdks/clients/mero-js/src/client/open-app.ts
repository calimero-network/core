/**
 * Opening a web app in one call: the person signs in (or up) on the node's
 * own sign-in page, and lands in their instance of the app, made for them
 * from the deployment on the consent page's install sheet when they have
 * none.
 *
 * {@link CalimeroClient.openApp} runs it and renders nothing:
 *
 * 1. Sign-in. Without a session it opens the node's account page
 *    ({@link CalimeroClient.openAccountPage}): a popup on desktop, a redirect
 *    on mobile. The passkey is made and used on the node's origin, so it is
 *    the account's and also approves on the consent page; a passkey made on
 *    the app's own page never does. A deployment that names a sign-up gate
 *    sends the person there first, on the node's page.
 * 2. Instances. It reads the person's instances of the package
 *    (`GET /apps?package=`, every page).
 * 3. Install. With none, it opens the consent page's install sheet
 *    (`install { package, deployment, name, newOrg }`), approved with the
 *    account's passkey, and answers the new instance.
 *
 * A redirect leaves the page: the call answers `redirecting`, and the same
 * call on the page the person comes back to goes on from where it stopped
 * (it reads the account page's or the consent page's return first). A popup
 * the browser blocks falls back to a redirect. In the popup itself, where the
 * node's pages send the person back to this page, the call answers `inPopup`
 * and leaves the return to the page that opened it. A call made while one is
 * under way in the same window answers what that one answers.
 *
 * Node side: `crates/node/src/account_page.rs` and the consent page in core;
 * [The account page](https://calimero-network.github.io/core/protocol/consent-page/#the-account-page).
 */

import { AccountPageUnavailable, CalimeroError, NotFound } from '../runtime/errors.js';
import type { CalimeroSession } from '../runtime/transport.js';
import { accountPageReturn, type AccountPageRequest, type AccountPageReturn, type AccountPageStarted } from './account-page.js';
import { consentReturn, type ConsentRequest, type ConsentResult, type ConsentStarted, type ResumeConsentOptions } from './approvals.js';

/** An instance as `GET /apps` lists it. */
export interface OpenAppInstance {
  appId: string;
  name: string;
  org: string;
  deployment?: string | null;
}

/** How often a popup is looked at for its return. */
export const POPUP_POLL_MS = 250;
/** How long a popup may stay open before the flow gives up on it: past the account page's and the consent page's ten minutes. */
export const POPUP_TIMEOUT_MS = 15 * 60 * 1000;
/** The popup's window name: one popup at a time. */
export const POPUP_NAME = 'calimero-sign-in';
/** The popup's size. */
export const POPUP_FEATURES = 'popup,width=480,height=720';
/** The media query that marks a touch-first device, where a redirect replaces the popup. */
export const MOBILE_QUERY = '(pointer: coarse)';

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
 * ({@link workspaceFromPath}). `deployment` is kept as `?deployment=`.
 */
export function workspaceSwitchUrl(appId: string, options: { deployment?: string | null } = {}): string {
  const id = encodeURIComponent(appId);
  const query = options.deployment ? `?deployment=${encodeURIComponent(options.deployment)}` : '';
  return `/app/${id}/w/${id}${query}`;
}

/** How {@link CalimeroClient.openApp} runs. */
export interface OpenAppOptions {
  /** The package the page is the frontend of. Default: the one the page's manifest names ({@link CalimeroClient.package}). */
  package?: string;
  /** The deployment a new instance is made from and the sign-up comes through. Default: the page's ({@link CalimeroClient.deployment}). */
  deployment?: string | null;
  /** `signIn` (default) or `signUp`: what the account page opens on. */
  mode?: 'signIn' | 'signUp';
  /** The account's name, for a sign-up. */
  name?: string;
  /** A sign-up invite token, where the cluster's policy asks for one. */
  invite?: string;
  /** Where the node's pages send the person back: an origin the cluster serves the package on. Default: this page, without its query and fragment. */
  returnTo?: string;
  /** `auto` (default): a popup, or a redirect on a touch-first device ({@link MOBILE_QUERY}) or where the popup is blocked. */
  display?: 'auto' | 'popup' | 'redirect';
  /** The instance made for a person who has none. */
  install?: {
    /** Its name (default: the package). */
    name?: string;
    /** The new organization made with it (default: named as the instance); `null` asks for none. */
    newOrg?: { name: string } | null;
    /** An organization the person is in, to put it in instead. */
    org?: string;
  };
  /** The page's URL. Default `location.href`. */
  href?: string;
}

/** What {@link CalimeroClient.openApp} answers. */
export type OpenAppResult =
  /**
   * Signed in, with the person's instances of the package; `installed` is
   * the one the install sheet just made, `null` when they had some.
   * `instances` is empty only when there is no deployment to install from.
   */
  | { status: 'ready'; instances: OpenAppInstance[]; installed: string | null; signedUp: boolean }
  /** The page is being sent to the node; call `openApp` again where the person comes back. */
  | { status: 'redirecting' }
  /** The person cancelled the sign-in, or declined (or closed) the install sheet. */
  | { status: 'cancelled'; step: 'signIn' | 'install' }
  /** This page is the flow's popup: the page that opened it reads the return and goes on. */
  | { status: 'inPopup' };

/** A window the flow opens pages in (the browser's, or a test's). */
export interface OpenAppWindow {
  open(url: string, target: string, features: string): PopupWindow | null;
  matchMedia?(query: string): { matches: boolean };
  location: { href: string };
  /** The window's name: {@link POPUP_NAME} in the flow's popup. */
  name?: string;
  /** The window that opened this one, if any. */
  opener?: unknown;
}

/** What the flow reads of a popup. */
export interface PopupWindow {
  closed: boolean;
  close(): void;
  location: { href: string };
}

/** What the flow needs of the client (its methods, bound). */
export interface OpenAppHost {
  session(): CalimeroSession | undefined;
  package: string | undefined;
  deployment: string | null;
  openAccountPage(request: AccountPageRequest, navigate: (url: string) => void): Promise<AccountPageStarted>;
  /** `href`: the URL the account page came back to; `undefined`: this page, whose fragment is then removed. */
  finishAccountPage(href: string | undefined): Promise<AccountPageReturn | null>;
  openConsentPage(request: ConsentRequest, navigate: (url: string) => void): Promise<ConsentStarted>;
  resumeConsent(options: ResumeConsentOptions): Promise<ConsentResult | null>;
  listApps(pkg: string): Promise<OpenAppInstance[]>;
  /** Waits `ms`; a test's clock. */
  sleep?(ms: number): Promise<void>;
  /** The browser window; a test's. */
  window?: OpenAppWindow;
}

/** A popup's URL, once it is back on this page's origin; `null` while it is elsewhere. */
function readHref(popup: PopupWindow): string | null {
  try {
    return popup.location.href;
  } catch {
    return null;
  }
}

/** The return `matches` finds in `popup`, or `null` once it is closed or the wait is over. */
async function awaitReturn(
  popup: PopupWindow,
  matches: (href: string) => boolean,
  sleep: (ms: number) => Promise<void>,
): Promise<string | null> {
  for (let waited = 0; waited < POPUP_TIMEOUT_MS; waited += POPUP_POLL_MS) {
    const href = readHref(popup);
    if (href && matches(href)) return href;
    if (popup.closed) return null;
    await sleep(POPUP_POLL_MS);
  }
  return null;
}

function hasAccountReturn(href: string): boolean {
  try {
    return accountPageReturn(href) !== null;
  } catch {
    return false;
  }
}

function hasConsentReturn(href: string): boolean {
  try {
    return new URL(href).searchParams.has('request_id');
  } catch {
    return false;
  }
}

/** The account page's `404`: a node without the page, unless it is the package the node does not know. */
function unavailable(error: unknown): unknown {
  if (error instanceof NotFound || (error instanceof CalimeroError && error.status === 404)) {
    const e = error as CalimeroError;
    if (/package/i.test(e.message)) return error;
    return new AccountPageUnavailable(e.message, e.details);
  }
  return error;
}

/** The flow under way in each window: one popup at a time, so one flow. */
const running = new WeakMap<object, Promise<OpenAppResult>>();

/** The flow of {@link CalimeroClient.openApp}. */
export function openApp(host: OpenAppHost, options: OpenAppOptions = {}): Promise<OpenAppResult> {
  const win = host.window ?? (globalThis as { window?: OpenAppWindow }).window;
  const underWay = win && running.get(win);
  if (underWay) return underWay;
  // Run up to its first await now, so a popup still opens within the click.
  const flow = run(host, win, options);
  if (!win) return flow;
  running.set(win, flow);
  const settled = () => {
    if (running.get(win) === flow) running.delete(win);
  };
  flow.then(settled, settled);
  return flow;
}

async function run(host: OpenAppHost, win: OpenAppWindow | undefined, options: OpenAppOptions): Promise<OpenAppResult> {
  const sleep = host.sleep ?? ((ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms)));
  const pkg = options.package ?? host.package;
  if (!pkg) throw new Error('openApp needs the package: pass `package`, or connect with `connectHere` on a page the cluster serves');
  const deployment = options.deployment === undefined ? host.deployment : options.deployment;
  const href = options.href ?? win?.location.href;
  if (!href) throw new Error('openApp needs the page: pass `href`');
  const here = new URL(href);
  const returnTo = options.returnTo ?? `${here.origin}${here.pathname}`;
  const mobile = win?.matchMedia?.(MOBILE_QUERY).matches ?? false;
  const wantsPopup = options.display === 'popup' || (options.display !== 'redirect' && !mobile);
  const fromAccountPage = hasAccountReturn(href);
  const fromConsent = !fromAccountPage && consentReturn(href) !== null;
  // The node's page sent the person back into the flow's popup: the opener reads this URL, so
  // it is left as it is (reading it here would take the return off it first).
  if ((fromAccountPage || fromConsent) && win?.name === POPUP_NAME && win.opener) {
    return { status: 'inPopup' };
  }

  // Opened before anything is awaited: a browser lets a page open a popup only close to the click.
  let popup: PopupWindow | null = null;
  if (!host.session() && !fromAccountPage && !fromConsent && wantsPopup && win) {
    popup = win.open('about:blank', POPUP_NAME, POPUP_FEATURES);
  }
  const done = () => {
    if (popup && !popup.closed) popup.close();
  };

  let signedUp = false;
  let installed: string | null = null;
  // `href` is the page itself: the default `location.href`, whose return parameters the client then removes.
  const own = options.href === undefined ? undefined : href;

  if (fromAccountPage) {
    const back = await host.finishAccountPage(own);
    if (back?.status === 'cancelled') return { status: 'cancelled', step: 'signIn' };
    signedUp = back?.mode === 'signUp';
  } else if (fromConsent) {
    const result = await host.resumeConsent(own === undefined ? {} : { href: own });
    if (result?.kind === 'install') {
      if (result.status !== 'approved') return { status: 'cancelled', step: 'install' };
      installed = (result.outcome as { appId?: string } | undefined)?.appId ?? null;
    }
  }

  if (!host.session()) {
    const request: AccountPageRequest = {
      package: pkg,
      returnTo,
      mode: options.mode ?? 'signIn',
      ...(deployment ? { deployment } : {}),
      ...(options.name ? { name: options.name } : {}),
      ...(options.invite ? { invite: options.invite } : {}),
    };
    const target = popup;
    try {
      await host.openAccountPage(request, (url) => {
        if (target) target.location.href = url;
        else if (win) win.location.href = url;
        else throw new Error('no window to open the account page in');
      });
    } catch (e) {
      done();
      throw unavailable(e);
    }
    if (!target) return { status: 'redirecting' };
    const back = await awaitReturn(target, hasAccountReturn, sleep);
    if (!back) {
      done();
      return { status: 'cancelled', step: 'signIn' };
    }
    const opened = await host.finishAccountPage(back);
    if (!opened || opened.status === 'cancelled') {
      done();
      return { status: 'cancelled', step: 'signIn' };
    }
    signedUp = opened.mode === 'signUp';
  }

  const instances = await host.listApps(pkg);
  if (instances.length > 0 || !deployment) {
    done();
    return { status: 'ready', instances, installed, signedUp };
  }

  // No instance yet: the install sheet, approved with the account's passkey.
  const name = options.install?.name ?? pkg;
  const newOrg = options.install?.newOrg === undefined ? { name } : options.install.newOrg;
  const subject = {
    package: pkg,
    deployment,
    name,
    ...(options.install?.org ? { org: options.install.org } : newOrg ? { newOrg } : {}),
  };
  const install = { kind: 'install', subject, returnTo } as ConsentRequest;
  // The sign-in's popup goes on to the sheet; one opened now may be blocked, and then the page goes itself.
  const sheet = popup && !popup.closed ? popup : wantsPopup && win ? win.open('about:blank', POPUP_NAME, POPUP_FEATURES) : null;
  popup = sheet;
  const started = await host.openConsentPage(install, (url) => {
    if (sheet) sheet.location.href = url;
    else if (win) win.location.href = url;
    else throw new Error('no window to open the consent page in');
  });
  if (!sheet) return { status: 'redirecting' };
  const back = await awaitReturn(sheet, hasConsentReturn, sleep);
  done();
  if (!back) return { status: 'cancelled', step: 'install' };
  const result = await host.resumeConsent({ href: back, requestId: started.requestId });
  if (!result || result.status !== 'approved') return { status: 'cancelled', step: 'install' };
  installed = (result.outcome as { appId?: string } | undefined)?.appId ?? null;
  return { status: 'ready', instances: await host.listApps(pkg), installed, signedUp };
}
