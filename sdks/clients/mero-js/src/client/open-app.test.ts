import { describe, expect, it } from 'vitest';

import {
  AccountPageUnavailable,
  PasskeySiteRefused,
  errorFrom,
} from '../runtime/errors.js';
import type { CalimeroSession } from '../runtime/transport.js';
import type { AccountPageReturn } from './account-page.js';
import type { ConsentRequest, ConsentResult } from './approvals.js';
import {
  POPUP_NAME,
  openApp,
  withWorkspace,
  workspaceFromPath,
  workspaceSwitchUrl,
  type OpenAppHost,
  type OpenAppInstance,
  type PopupWindow,
} from './open-app.js';

const PAGE = 'https://notes.apps.example/1.0.0/';
const NODE = 'https://node.example';

/** A popup whose URL reads only once it is back on the app's origin, as a browser's does. */
class FakePopup implements PopupWindow {
  closed = false;
  private href = 'about:blank';
  readonly visited: string[] = [];
  /** Where the node's page sends the person back, once it was opened. */
  constructor(private readonly back: (url: string) => string | null) {}
  location = (() => {
    const self = this;
    return {
      get href(): string {
        if (self.href.startsWith(NODE)) throw new Error('cross-origin');
        return self.href;
      },
      set href(url: string) {
        self.visited.push(url);
        const back = self.back(url);
        self.href = back ?? url;
        if (back === null) self.closed = true;
      },
    };
  })();
  close(): void {
    this.closed = true;
  }
}

interface Harness {
  host: OpenAppHost;
  opened: string[];
  installs: ConsentRequest[];
  popups: FakePopup[];
  assigned: string[];
}

function harness(options: {
  session?: boolean;
  instances?: OpenAppInstance[][];
  mobile?: boolean;
  back?: (url: string) => string | null;
  accountPage?: () => Promise<never>;
  listApps?: () => Promise<never>;
  consentPage?: () => Promise<never>;
  consent?: ConsentResult | null;
  popupBlocked?: boolean;
  href?: string;
}): Harness {
  let session: CalimeroSession | undefined = options.session
    ? { accountId: 'a', sessionToken: 't', expiresAt: 0, refreshToken: 'r' }
    : undefined;
  const lists = [...(options.instances ?? [[]])];
  const h: Harness = { host: undefined as unknown as OpenAppHost, opened: [], installs: [], popups: [], assigned: [] };
  const back =
    options.back ??
    ((url: string) =>
      url.includes('/account/') ? `${PAGE}#state=1.r&box=b` : url.includes('/consent/') ? `${PAGE}?request_id=c1&result=approved` : url);
  h.host = {
    session: () => session,
    package: 'com.example.notes',
    deployment: 'dep1',
    openAccountPage: async (request, navigate) => {
      if (options.accountPage) return options.accountPage();
      h.opened.push(JSON.stringify(request));
      navigate(`${NODE}/account/1.r`);
      return { requestId: '1.r', url: `${NODE}/account/1.r`, expiresAt: 0 };
    },
    finishAccountPage: async (): Promise<AccountPageReturn | null> => {
      session = { accountId: 'a', sessionToken: 't', expiresAt: 0, refreshToken: 'r' };
      return {
        status: 'signedIn',
        mode: 'signUp',
        session,
        package: 'com.example.notes',
        nodeUrl: NODE,
        nodes: [],
      };
    },
    openConsentPage: async (request, navigate) => {
      if (options.consentPage) return options.consentPage();
      h.installs.push(request);
      navigate(`${NODE}/consent/c1`);
      return { requestId: 'c1', url: `${NODE}/consent/c1`, expiresAt: 0 } as never;
    },
    resumeConsent: async () =>
      options.consent === undefined
        ? ({ requestId: 'c1', kind: 'install', status: 'approved', decidedAt: 1, outcome: { appId: 'new-app', links: {} } } as unknown as ConsentResult)
        : options.consent,
    listApps: async () => (options.listApps ? options.listApps() : (lists.shift() ?? [])),
    sleep: async () => {},
    window: {
      open: (url, target) => {
        expect(target).toBe(POPUP_NAME);
        if (options.popupBlocked) return null;
        const p = new FakePopup(back);
        p.location.href = url;
        h.popups.push(p);
        return p;
      },
      matchMedia: () => ({ matches: options.mobile ?? false }),
      location: {
        get href() {
          return options.href ?? PAGE;
        },
        set href(url: string) {
          h.assigned.push(url);
        },
      },
    },
  };
  return h;
}

const instance = (appId: string): OpenAppInstance => ({ appId, name: appId, org: 'o', deployment: 'dep1' });

describe('openApp', () => {
  it('closes its popup when listing the instances fails after the sign-in', async () => {
    const down = new Error('503 UNAVAILABLE');
    const h = harness({ listApps: async () => Promise.reject(down) });
    await expect(openApp(h.host)).rejects.toBe(down);
    expect(h.popups).toHaveLength(1);
    expect(h.popups[0].closed).toBe(true);
  });

  it('signs in on the node page in a popup and answers the instances the person has', async () => {
    const h = harness({ instances: [[instance('a1'), instance('a2')]] });
    const r = await openApp(h.host);
    expect(r).toEqual({ status: 'ready', instances: [instance('a1'), instance('a2')], installed: null, signedUp: true });
    expect(h.popups).toHaveLength(1);
    expect(h.popups[0].visited[1]).toBe(`${NODE}/account/1.r`);
    expect(h.popups[0].closed).toBe(true);
    expect(JSON.parse(h.opened[0])).toEqual({
      package: 'com.example.notes',
      returnTo: PAGE,
      mode: 'signIn',
      deployment: 'dep1',
    });
    expect(h.installs).toHaveLength(0);
  });

  it('opens the install sheet in the same popup for a person with no instance', async () => {
    const h = harness({ instances: [[], [instance('new-app')]] });
    const r = await openApp(h.host, { install: { name: 'Team notes' } });
    expect(r).toEqual({ status: 'ready', instances: [instance('new-app')], installed: 'new-app', signedUp: true });
    expect(h.popups).toHaveLength(1);
    expect(h.installs[0]).toEqual({
      kind: 'install',
      subject: { package: 'com.example.notes', deployment: 'dep1', name: 'Team notes', newOrg: { name: 'Team notes' } },
      returnTo: PAGE,
    });
  });

  it('redirects on a touch-first device and goes on where the person comes back', async () => {
    const h = harness({ mobile: true });
    expect(await openApp(h.host)).toEqual({ status: 'redirecting' });
    expect(h.popups).toHaveLength(0);
    expect(h.assigned).toEqual([`${NODE}/account/1.r`]);

    const back = harness({ mobile: true, href: `${PAGE}#state=1.r&box=b`, instances: [[instance('a1')]] });
    expect(await openApp(back.host)).toEqual({ status: 'ready', instances: [instance('a1')], installed: null, signedUp: true });
    expect(back.opened).toHaveLength(0);
  });

  it('falls back to a redirect when the browser blocks the popup', async () => {
    const h = harness({ popupBlocked: true });
    expect(await openApp(h.host)).toEqual({ status: 'redirecting' });
    expect(h.assigned).toEqual([`${NODE}/account/1.r`]);
  });

  it('answers the install the consent page made, read from the node, after a redirect', async () => {
    const h = harness({ session: true, href: `${PAGE}?request_id=c1&result=approved`, instances: [[instance('new-app')]] });
    expect(await openApp(h.host)).toEqual({ status: 'ready', instances: [instance('new-app')], installed: 'new-app', signedUp: false });
    const declined = harness({
      session: true,
      href: `${PAGE}?request_id=c1&result=declined`,
      consent: { requestId: 'c1', kind: 'install', status: 'declined', decidedAt: 1 } as unknown as ConsentResult,
    });
    expect(await openApp(declined.host)).toEqual({ status: 'cancelled', step: 'install' });
  });

  it('answers a cancelled sign-in when the popup is closed', async () => {
    const h = harness({ back: (url) => (url.includes('/account/') ? null : url) });
    expect(await openApp(h.host)).toEqual({ status: 'cancelled', step: 'signIn' });
  });

  it('answers no install without a deployment', async () => {
    const h = harness({ session: true });
    expect(await openApp(h.host, { deployment: null })).toEqual({ status: 'ready', instances: [], installed: null, signedUp: false });
    expect(h.installs).toHaveLength(0);
  });

  it('runs one flow for calls made while one is under way', async () => {
    const h = harness({ instances: [[instance('a1')], [instance('a1')]] });
    const [first, second] = await Promise.all([openApp(h.host), openApp(h.host)]);
    expect(second).toEqual(first);
    expect(h.popups).toHaveLength(1);
    expect(h.opened).toHaveLength(1);
  });

  it('leaves the return to the page that opened the popup when it runs in that popup', async () => {
    const h = harness({ href: `${PAGE}#state=1.r&box=b` });
    let finished = 0;
    h.host.finishAccountPage = async () => {
      finished += 1;
      return null;
    };
    const win = h.host.window as { name?: string; opener?: unknown };
    win.name = POPUP_NAME;
    win.opener = {};
    expect(await openApp(h.host)).toEqual({ status: 'inPopup' });
    expect(finished).toBe(0);
    expect(h.popups).toHaveLength(0);
    const consent = harness({ session: true, href: `${PAGE}?request_id=c1&result=approved` });
    Object.assign(consent.host.window as object, { name: POPUP_NAME, opener: {} });
    expect(await openApp(consent.host)).toEqual({ status: 'inPopup' });
  });

  it('passes the sign-up options to the account page', async () => {
    const h = harness({});
    await openApp(h.host, { mode: 'signUp', name: 'Ada', invite: 'tok', returnTo: 'https://other.example/' });
    expect(JSON.parse(h.opened[0])).toEqual({
      package: 'com.example.notes',
      returnTo: 'https://other.example/',
      mode: 'signUp',
      name: 'Ada',
      invite: 'tok',
      deployment: 'dep1',
    });
  });

  it('answers a cancelled sign-in when the account page says so', async () => {
    const h = harness({ href: `${PAGE}#state=1.r&cancelled=1` });
    h.host.finishAccountPage = async () => ({ status: 'cancelled', requestId: '1.r' });
    expect(await openApp(h.host)).toEqual({ status: 'cancelled', step: 'signIn' });
  });

  it('skips the sign-in for a person who has a session', async () => {
    const h = harness({ session: true, instances: [[instance('a1')]] });
    expect(await openApp(h.host)).toEqual({ status: 'ready', instances: [instance('a1')], installed: null, signedUp: false });
    expect(h.popups).toHaveLength(0);
    expect(h.opened).toHaveLength(0);
  });


  it('needs the package and the page', async () => {
    const h = harness({});
    h.host.package = undefined;
    await expect(openApp(h.host)).rejects.toThrow(/needs the package/);
  });

  it('throws a typed error against a node without the account page', async () => {
    const h = harness({ accountPage: async () => Promise.reject(errorFrom(404, '')) });
    await expect(openApp(h.host)).rejects.toBeInstanceOf(AccountPageUnavailable);
    expect(h.popups[0].closed).toBe(true);
  });

  it('passes on any refusal the node itself gave', async () => {
    const refused = errorFrom(404, { error: 'NOT_FOUND', message: 'no such origin' });
    const h = harness({ accountPage: async () => Promise.reject(refused) });
    await expect(openApp(h.host)).rejects.toBe(refused);
    expect(h.popups[0].closed).toBe(true);
  });

  it('closes the install sheet it opened when the node refuses the install', async () => {
    const refused = new Error('409 USES_NOT_INSTALLED');
    const h = harness({ session: true, consentPage: async () => Promise.reject(refused) });
    await expect(openApp(h.host)).rejects.toBe(refused);
    expect(h.popups).toHaveLength(1);
    expect(h.popups[0].closed).toBe(true);
  });
});

describe('workspace paths', () => {
  it('keeps the workspace in the path', () => {
    expect(workspaceFromPath('/1.0.0/w/app%201')).toBe('app 1');
    expect(workspaceFromPath('/1.0.0/')).toBeNull();
    expect(withWorkspace('/1.0.0/', 'a1')).toBe('/1.0.0/w/a1');
    expect(withWorkspace('/1.0.0/w/old', 'a1')).toBe('/1.0.0/w/a1');
    expect(workspaceSwitchUrl('a1', { deployment: 'd' })).toBe('/app/a1/w/a1?deployment=d');
  });
});

describe('typed refusals', () => {
  it('types a passkey held to another site by its reason, not its wording', () => {
    const details = { reason: 'SITE_PASSKEY' };
    expect(errorFrom(401, { error: 'UNAUTHENTICATED', message: 'any words', details })).toBeInstanceOf(PasskeySiteRefused);
    expect(errorFrom(403, { error: 'ASSERTION_REFUSED', message: 'any words', details })).toBeInstanceOf(PasskeySiteRefused);
    expect(errorFrom(401, { error: 'UNAUTHENTICATED', message: 'registered for another site' })).not.toBeInstanceOf(
      PasskeySiteRefused,
    );
  });
});
