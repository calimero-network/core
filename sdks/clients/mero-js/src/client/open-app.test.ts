/**
 * `client.openApp`: a person opens an app from a deployment's host and lands
 * in an instance, against the stand-in node through the real sealed channel,
 * with the routes and bodies core's node takes (`GET /apps?package=`,
 * `register/*`, `POST /apps`). Synthetic data only.
 */

import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';

import { StandInNode } from '../../tests/support/stand-in-node.js';
import { CalimeroClient } from './calimero-client.js';
import { withWorkspace, workspaceFromPath, workspaceSwitchUrl, type OpenAppStep } from './open-app.js';
import {
  AdmissionRequired,
  CalimeroError,
  InstancesFull,
  LoginRequired,
  PasskeySiteRefused,
  errorFrom,
} from '../runtime/errors.js';
import type { PasskeyProvider } from '../runtime/passkey.js';

const node = new StandInNode();
beforeAll(() => node.start());
afterAll(() => node.stop());

const PKG = 'com.example.notes';
const DEPLOYMENT = 'dep-1';
const PAGE = 'https://d1.apps.example/1.0.0/?deployment=dep-1';
const SESSION = { accountId: 'acc-1', sessionToken: 'tok', expiresAt: 9e9, refreshToken: 'r' };
const CHALLENGE = { challengeId: 'c-1', challenge: 'AAEC', rpId: 'd1.apps.example' };

const app = (appId: string, org = `org-${appId}`) => ({
  appId,
  name: `notes ${appId}`,
  owner: 'acc-1',
  org,
  bundle: 'b',
  package: PKG,
  version: '1.0.0',
  deployment: DEPLOYMENT,
});

const passkey: PasskeyProvider = {
  create: vi.fn(async () => ({ attestationObject: 'ao', clientDataJson: 'cd' })),
  get: vi.fn(async () => ({ credentialId: 'cred', authenticatorData: 'ad', clientDataJson: 'cd', signature: 'sig' })),
};

const client = () => new CalimeroClient({ baseUrl: node.url, policy: { allowMock: true } });
const sent = () => node.requests.map((r) => `${r.head.method} ${r.head.path}`);
const bodyOf = (path: string) => node.requests.filter((r) => r.head.path === path).map((r) => r.body);

type Reply = { status: number; json: unknown };
type Route = (body: Record<string, unknown>) => Reply;

/**
 * The node: every route answers as core does, unless `routes` overrides it.
 * A known passkey signs in; the account reaches `apps`.
 */
function serve(apps: unknown[], routes: Record<string, Route> = {}) {
  const defaults: Record<string, Route> = {
    'POST /auth/passkey/login/begin': () => ({ status: 200, json: { challengeId: 'l-1', options: CHALLENGE } }),
    'POST /auth/passkey/login/finish': () => ({ status: 200, json: SESSION }),
    'POST /auth/passkey/register/begin': () => ({ status: 200, json: { challengeId: 'r-1', options: { challenge: 'AAEC' } } }),
    'POST /auth/passkey/register/finish': (body) =>
      body.confirm
        ? { status: 200, json: SESSION }
        : { status: 412, json: { status: 412, error: 'CONFIRM_REQUIRED', message: 'sign', details: CHALLENGE } },
    [`GET /apps?package=${PKG}`]: () => ({ status: 200, json: { items: apps, next: null } }),
  };
  node.answer = (head, body) => {
    const key = `${head.method} ${head.path}`;
    const route = routes[key] ?? defaults[key];
    if (!route) return { status: 404, json: { status: 404, error: 'NOT_FOUND', message: key } };
    return route(body);
  };
}

/** The node's answer to `POST /apps`. */
const created = (appId: string): Reply => ({ status: 200, json: { appId, group: 7, replicas: [1, 2, 3], compute: false, links: {} } });

const base = { passkey, package: PKG, deployment: DEPLOYMENT, origin: null, href: PAGE } as const;

beforeEach(() => {
  node.requests.length = 0;
  vi.mocked(passkey.create).mockClear();
  vi.mocked(passkey.get).mockClear();
});
afterEach(() => vi.unstubAllGlobals());

describe('client.openApp', () => {
  it('a known user with one instance signs in and lands in it', async () => {
    serve([app('app-1')]);
    const step = await client().openApp(base);
    expect(step).toMatchObject({ state: 'open', appId: 'app-1', path: '/1.0.0/w/app-1', signedUp: false });
    expect(step.state === 'open' && step.app?.name).toBe('notes app-1');
    expect(sent()).toEqual([
      'POST /auth/passkey/login/begin',
      'POST /auth/passkey/login/finish',
      `GET /apps?package=${PKG}`,
    ]);
    expect(passkey.create).not.toHaveBeenCalled();
  });

  it('a new user: PASSKEY_UNKNOWN_HERE, then sign-up through the deployment, and the session creates their instance itself', async () => {
    let apps: unknown[] = [];
    serve([], {
      'POST /auth/passkey/login/finish': () => ({ status: 401, json: { status: 401, error: 'PASSKEY_UNKNOWN_HERE', message: '' } }),
      [`GET /apps?package=${PKG}`]: () => ({ status: 200, json: { items: apps, next: null } }),
      'POST /apps': () => {
        apps = [app('app-new')];
        return created('app-new');
      },
    });
    const step = await client().openApp({ ...base, name: 'Ana', install: { name: 'Notes', newOrg: { name: 'Notes · Ana' } } });

    expect(step).toMatchObject({ state: 'open', appId: 'app-new', path: '/1.0.0/w/app-new', signedUp: true });
    expect(step.state === 'open' && step.app?.name).toBe('notes app-new');
    expect(sent()).toEqual([
      'POST /auth/passkey/login/begin',
      'POST /auth/passkey/login/finish',
      'POST /auth/passkey/register/begin',
      'POST /auth/passkey/register/finish',
      'POST /auth/passkey/register/finish',
      `GET /apps?package=${PKG}`,
      'POST /apps',
      `GET /apps?package=${PKG}`,
    ]);
    // The sign-up names the deployment it came through, on both halves.
    expect(bodyOf('/auth/passkey/register/begin')).toEqual([{ name: 'Ana', deployment: DEPLOYMENT }]);
    expect(bodyOf('/auth/passkey/register/finish')[0]).toEqual({
      challengeId: 'r-1',
      registration: { attestationObject: 'ao', clientDataJson: 'cd' },
      deployment: DEPLOYMENT,
    });
    expect(bodyOf('/apps')).toEqual([{ package: PKG, deployment: DEPLOYMENT, name: 'Notes', newOrg: { name: 'Notes · Ana' } }]);
  });

  it('never goes through the consent page: a signed-in person with none gets an instance in a new organization named as it', async () => {
    serve([], { 'POST /apps': () => created('app-new') });
    const c = client();
    c.useSession(SESSION);
    const step = await c.openApp(base);
    expect(step).toMatchObject({ state: 'open', appId: 'app-new', signedUp: false });
    expect(bodyOf('/apps')).toEqual([{ package: PKG, deployment: DEPLOYMENT, name: PKG, newOrg: { name: PKG } }]);
    expect(sent().some((p) => p.includes('/consent/'))).toBe(false);
  });

  it('ORG_REQUIRED (several organizations, none named): asks again with a new organization', async () => {
    serve([], {
      'POST /apps': (body) =>
        body.newOrg ? created('app-new') : { status: 400, json: { status: 400, error: 'ORG_REQUIRED', message: 'name one' } },
    });
    const c = client();
    c.useSession(SESSION);
    const step = await c.openApp({ ...base, install: { name: 'Notes', newOrg: null } });
    expect(step).toMatchObject({ state: 'open', appId: 'app-new' });
    expect(bodyOf('/apps')).toEqual([
      { package: PKG, deployment: DEPLOYMENT, name: 'Notes' },
      { package: PKG, deployment: DEPLOYMENT, name: 'Notes', newOrg: { name: 'Notes' } },
    ]);
  });

  it('STANDALONE_INSTANCE (an organization named for a release that makes its own): asks again naming none', async () => {
    serve([], {
      'POST /apps': (body) =>
        body.org ? { status: 400, json: { status: 400, error: 'STANDALONE_INSTANCE', message: 'name none' } } : created('app-new'),
    });
    const c = client();
    c.useSession(SESSION);
    const step = await c.openApp({ ...base, install: { name: 'Notes', org: 'org-team' } });
    expect(step).toMatchObject({ state: 'open', appId: 'app-new' });
    expect(bodyOf('/apps')).toEqual([
      { package: PKG, deployment: DEPLOYMENT, name: 'Notes', org: 'org-team' },
      { package: PKG, deployment: DEPLOYMENT, name: 'Notes', newOrg: { name: 'Notes' } },
    ]);
  });

  it("ORG_INSTANCE (a release whose instances go into the person's organization): asks again without a new one", async () => {
    serve([], {
      'POST /apps': (body) =>
        body.newOrg ? { status: 400, json: { status: 400, error: 'ORG_INSTANCE', message: 'makes none' } } : created('app-new'),
    });
    const c = client();
    c.useSession(SESSION);
    const step = await c.openApp(base);
    expect(step).toMatchObject({ state: 'open', appId: 'app-new' });
    expect(bodyOf('/apps')).toEqual([
      { package: PKG, deployment: DEPLOYMENT, name: PKG, newOrg: { name: PKG } },
      { package: PKG, deployment: DEPLOYMENT, name: PKG },
    ]);
  });

  it('another refusal of POST /apps reaches the caller, sent once', async () => {
    serve([], { 'POST /apps': () => ({ status: 400, json: { status: 400, error: 'NOT_OFFERED', message: 'no' } }) });
    const c = client();
    c.useSession(SESSION);
    const error = await c.openApp(base).catch((e: unknown) => e);
    expect(error).toMatchObject({ status: 400, code: 'NOT_OFFERED' });
    expect(sent().filter((p) => p === 'POST /apps')).toHaveLength(1);
  });

  it('ADMISSION_REQUIRED: answers needsAdmission, and `retry` finishes the same sign-up with the admission', async () => {
    serve([app('app-1')], {
      'POST /auth/passkey/register/finish': (body) => {
        if (body.admission !== 'adm-1') {
          return { status: 403, json: { status: 403, error: 'ADMISSION_REQUIRED', message: 'this deployment needs an admission', details: { gate: 'captcha' } } };
        }
        return body.confirm
          ? { status: 200, json: SESSION }
          : { status: 412, json: { status: 412, error: 'CONFIRM_REQUIRED', message: 'sign', details: CHALLENGE } };
      },
    });
    const step = await client().openApp({ ...base, start: 'signUp' });
    expect(step.state).toBe('needsAdmission');
    if (step.state !== 'needsAdmission') throw new Error('unreachable');
    expect(step.error).toBeInstanceOf(AdmissionRequired);
    expect(step.error.details).toEqual({ gate: 'captcha' });
    expect(step.registration).toEqual({ attestationObject: 'ao', clientDataJson: 'cd' });

    const done = await step.retry('adm-1');
    expect(done).toMatchObject({ state: 'open', appId: 'app-1', signedUp: true });
    // One passkey made; the retry finishes its challenge with the admission.
    expect(passkey.create).toHaveBeenCalledTimes(1);
    const finishes = bodyOf('/auth/passkey/register/finish');
    expect(finishes.map((b) => [b.challengeId, b.admission ?? null, !!b.confirm])).toEqual([
      ['r-1', null, false],
      ['r-1', 'adm-1', false],
      ['r-1', 'adm-1', true],
    ]);
    expect(sent().filter((p) => p.endsWith('/register/begin'))).toHaveLength(1);
  });

  it('INSTANCES_FULL: answers full, and creates nothing', async () => {
    serve([], {
      'POST /apps': () => ({ status: 409, json: { status: 409, error: 'INSTANCES_FULL', message: 'this deployment is full' } }),
    });
    const c = client();
    c.useSession(SESSION);
    const step = await c.openApp(base);
    expect(step.state).toBe('full');
    expect(step.state === 'full' && step.error).toBeInstanceOf(InstancesFull);
    expect(sent().filter((p) => p === 'POST /apps')).toHaveLength(1);
  });

  it('several instances, over two pages: offers a pick of all of them, and the choice is kept in the path', async () => {
    serve([], {
      // The node answers `{ items, next }`, a page at a time; the second page is behind `next`.
      [`GET /apps?package=${PKG}`]: () => ({ status: 200, json: { items: [app('app-1', 'org-mine')], next: 'c-2' } }),
      [`GET /apps?package=${PKG}&cursor=c-2`]: () => ({ status: 200, json: { items: [app('app-2', 'org-team')], next: null } }),
    });
    const step = await client().openApp(base);
    expect(sent().filter((p) => p.startsWith('GET /apps'))).toEqual([`GET /apps?package=${PKG}`, `GET /apps?package=${PKG}&cursor=c-2`]);
    expect(step.state).toBe('pick');
    if (step.state !== 'pick') throw new Error('unreachable');
    expect(step.apps.map((a) => [a.appId, a.org])).toEqual([
      ['app-1', 'org-mine'],
      ['app-2', 'org-team'],
    ]);
    expect(step.choose('app-2')).toMatchObject({ state: 'open', appId: 'app-2', path: '/1.0.0/w/app-2' });
    expect(() => step.choose('app-9')).toThrow(/not one of/);

    // A reload of the kept path opens the same workspace, without a pick.
    serve([app('app-1', 'org-mine'), app('app-2', 'org-team')]);
    const again = await client().openApp({ ...base, href: 'https://d1.apps.example/1.0.0/w/app-2?deployment=dep-1' });
    expect(again).toMatchObject({ state: 'open', appId: 'app-2', path: '/1.0.0/w/app-2' });
  });

  it("keeps the opened workspace in the page's own address", async () => {
    const replaced: string[] = [];
    vi.stubGlobal('location', { href: PAGE, origin: 'https://d1.apps.example' });
    vi.stubGlobal('history', { state: null, replaceState: (_s: unknown, _u: string, url?: string) => replaced.push(url ?? '') });
    serve([app('app-1'), app('app-2')]);
    const step = await client().openApp({ passkey, package: PKG, deployment: DEPLOYMENT });
    if (step.state !== 'pick') throw new Error(`expected a pick, got ${step.state}`);
    step.choose('app-1');
    expect(replaced).toEqual(['/1.0.0/w/app-1?deployment=dep-1']);
    // The ceremonies named the page's origin.
    expect(bodyOf('/auth/passkey/login/begin')).toEqual([{ origin: 'https://d1.apps.example' }]);
  });

  it('a passkey held to another site: PasskeySiteRefused, with no retry and no sign-up', async () => {
    serve([app('app-1')], {
      'POST /auth/passkey/login/finish': () => ({
        status: 401,
        json: { status: 401, error: 'UNAUTHENTICATED', message: 'this passkey was registered for another site' },
      }),
    });
    const error = await client().openApp(base).catch((e: unknown) => e);
    expect(error).toBeInstanceOf(PasskeySiteRefused);
    expect(error).not.toBeInstanceOf(LoginRequired);
    expect(sent()).toEqual(['POST /auth/passkey/login/begin', 'POST /auth/passkey/login/finish']);
    expect(passkey.create).not.toHaveBeenCalled();
  });

  it('a site refusal of POST /apps (403 ASSERTION_REFUSED) is thrown as PasskeySiteRefused, not retried', async () => {
    serve([], {
      'POST /apps': () => ({
        status: 403,
        json: { status: 403, error: 'ASSERTION_REFUSED', message: 'this passkey was registered for another site' },
      }),
    });
    const c = client();
    c.useSession(SESSION);
    const error = await c.openApp(base).catch((e: unknown) => e);
    expect(error).toBeInstanceOf(PasskeySiteRefused);
    expect(error).toMatchObject({ status: 403, code: 'ASSERTION_REFUSED' });
    expect(sent().filter((p) => p === 'POST /apps')).toHaveLength(1);
  });

  it('without a deployment: the sign-up sends what it always did, and no instance is created', async () => {
    serve([]);
    const step = await client().openApp({ ...base, deployment: null, start: 'signUp', name: 'Ana' });
    expect(step).toEqual({ state: 'noDeployment' });
    expect(bodyOf('/auth/passkey/register/begin')).toEqual([{ name: 'Ana' }]);
    expect(Object.keys(bodyOf('/auth/passkey/register/finish')[0]).sort()).toEqual(['challengeId', 'registration']);
    expect(sent()).not.toContain('POST /apps');

    // `signUp` itself, without a deployment: unchanged.
    node.requests.length = 0;
    await client().signUp(passkey, 'Ana', { origin: null, invite: 'inv-1' });
    expect(bodyOf('/auth/passkey/register/begin')).toEqual([{ name: 'Ana', invite: 'inv-1' }]);
    expect(Object.keys(bodyOf('/auth/passkey/register/finish')[0]).sort()).toEqual(['challengeId', 'invite', 'registration']);
  });

  it('a dismissed passkey prompt is cancelled, not a sign-up', async () => {
    serve([]);
    const dismissed: PasskeyProvider = {
      ...passkey,
      get: async () => {
        throw Object.assign(new Error('dismissed'), { name: 'NotAllowedError' });
      },
    };
    const step: OpenAppStep = await client().openApp({ ...base, passkey: dismissed });
    expect(step).toEqual({ state: 'cancelled', step: 'signIn' });
    expect(sent()).not.toContain('POST /auth/passkey/register/begin');
  });
});

describe('client.workspaces', () => {
  it("lists the package's instances with each organization's name where the session reads it", async () => {
    serve([], {
      [`GET /apps?package=${PKG}`]: () => ({ status: 200, json: { items: [app('app-1', 'org-mine')], next: 'c-2' } }),
      [`GET /apps?package=${PKG}&cursor=c-2`]: () => ({ status: 200, json: { items: [app('app-2', 'org-team')], next: null } }),
      'GET /orgs/org-mine?limit=1': () => ({ status: 200, json: { orgId: 'org-mine', name: 'Notes · Ana' } }),
      'GET /orgs/org-team?limit=1': () => ({ status: 403, json: { status: 403, error: 'FORBIDDEN', message: 'no' } }),
    });
    const c = client();
    c.useSession(SESSION);
    const list = await c.workspaces(PKG, { orgNames: true });
    expect(list.map(({ appId, name, org, orgName }) => ({ appId, name, org, orgName }))).toEqual([
      { appId: 'app-1', name: 'notes app-1', org: 'org-mine', orgName: 'Notes · Ana' },
      { appId: 'app-2', name: 'notes app-2', org: 'org-team', orgName: undefined },
    ]);
  });
});

describe('workspace paths', () => {
  it('reads, sets and switches the workspace the path keeps', () => {
    expect(workspaceFromPath('/1.0.0/w/app-1')).toBe('app-1');
    expect(workspaceFromPath('/1.0.0/w/app-1/notes/3')).toBe('app-1');
    expect(workspaceFromPath('/1.0.0/')).toBeNull();
    expect(withWorkspace('/1.0.0/', 'app-1')).toBe('/1.0.0/w/app-1');
    expect(withWorkspace('/1.0.0/w/app-1', 'app-2')).toBe('/1.0.0/w/app-2');
    expect(withWorkspace('/', 'a b')).toBe('/w/a%20b');
    expect(workspaceSwitchUrl('app-2')).toBe('/app/app-2/w/app-2');
    expect(workspaceSwitchUrl('app-2', { deployment: DEPLOYMENT })).toBe('/app/app-2/w/app-2?deployment=dep-1');
  });
});

describe('errorFrom', () => {
  it('types the site refusal, admissions and a full deployment, and leaves other refusals as they were', () => {
    expect(errorFrom(403, { error: 'ASSERTION_REFUSED', message: 'this passkey was registered for another site' })).toBeInstanceOf(PasskeySiteRefused);
    const other = errorFrom(403, { error: 'ASSERTION_REFUSED', message: 'signature mismatch' });
    expect(other).not.toBeInstanceOf(PasskeySiteRefused);
    expect(other).toBeInstanceOf(CalimeroError);
    expect(errorFrom(401, { error: 'UNAUTHENTICATED', message: 'expired' })).toBeInstanceOf(LoginRequired);
    expect(errorFrom(403, { error: 'ADMISSION_REQUIRED', message: '' })).toBeInstanceOf(AdmissionRequired);
    expect(errorFrom(409, { error: 'INSTANCES_FULL', message: '' })).toBeInstanceOf(InstancesFull);
    // The envelope as the node sends it: `{ status, error, message, details? }`.
    const admission = errorFrom(403, { status: 403, error: 'ADMISSION_REQUIRED', message: 'gated', details: { gate: 'captcha' } });
    expect(admission).toBeInstanceOf(AdmissionRequired);
    expect(admission).toMatchObject({ status: 403, code: 'ADMISSION_REQUIRED', message: '403 ADMISSION_REQUIRED: gated', details: { gate: 'captcha' } });
    expect(errorFrom(401, { status: 401, error: 'UNAUTHENTICATED', message: 'this passkey was registered for another site' })).toBeInstanceOf(PasskeySiteRefused);
  });
});
