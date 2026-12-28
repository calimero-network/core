import fs from 'node:fs';
import path from 'node:path';
import { expect, test } from '@playwright/test';
import { extensionInTheWay, launch } from '../support/browser.mjs';
import { ROOT } from '../support/env.mjs';

// The account page's script against a node answered here: refusals reach the page through the
// begin's and the finish's answers, and each leaves the person a way on.
const NODE = 'http://localhost:9';
const ID = '1.refusals';
const GATE = `${NODE}/gate?request=${ID}`;
const SITE_PASSKEY = 'this passkey was made inside an app and answers only there; go back to the app';

function pageHtml() {
  const dir = path.join(ROOT, 'crates/node/src');
  const read = (f) => fs.readFileSync(path.join(dir, f), 'utf8');
  const common = read('consent_page/common.js');
  return read('account_page/page.html')
    .replace('/*STYLE*/', read('account_page/page.css'))
    .replace('/*SCRIPT*/', `${common}\n${read('account_page/page.js')}`);
}

const json = (body, status = 200) => ({
  status,
  contentType: 'application/json',
  body: JSON.stringify(body),
});

/** Serve the page at `NODE` with `mode`'s model; `answer` takes the step (and what it was sent) and gives its reply. */
async function serve(page, mode, answer, opens = []) {
  await page.route(`${NODE}/**`, (route) => {
    const url = new URL(route.request().url());
    if (url.pathname === `/account/${ID}`) {
      return route.fulfill({ status: 200, contentType: 'text/html', body: pageHtml() });
    }
    if (url.pathname === `/account/${ID}/model`) {
      const refused = answer('model');
      if (refused) return route.fulfill(refused);
      return route.fulfill(
        json({
          gate: null,
          opens,
          requestId: ID,
          mode,
          app: { package: 'com.test.gate', name: 'Gate test', returnOrigin: 'http://app.localhost:9' },
          cluster: 'test',
          rpId: 'localhost',
          name: '',
          invited: false,
          expiresAt: Math.floor(Date.now() / 1000) + 600,
        }),
      );
    }
    if (url.pathname.startsWith(`/account/${ID}/`)) {
      const reply = answer(url.pathname.slice(`/account/${ID}/`.length), route.request().postDataJSON());
      if (reply) return route.fulfill(reply);
    }
    if (url.pathname === '/gate')
      return route.fulfill({ status: 200, contentType: 'text/html', body: 'gate' });
    return route.fulfill({ status: 404, body: '' });
  });
}

const refusal = (error, message, details) => ({ error, message, ...(details && { details }) });

test('a gate named after the page read its model sends the next click to the gate', async () => {
  const browser = await launch();
  try {
    const page = await browser.newPage();
    await serve(page, 'signUp', (step) =>
      step === 'begin' ? json(refusal('ADMISSION_REQUIRED', 'a gate first', { gate: GATE }), 403) : null,
    );
    await page.goto(`${NODE}/account/${ID}`);
    await expect(page.locator('#go-label')).toHaveText('Continue');
    await page.click('#go');
    await page.waitForURL(GATE);
  } finally {
    await browser.close();
  }
});

test('a gate that did not admit the person says so and offers the way back', async () => {
  const browser = await launch();
  try {
    const page = await browser.newPage();
    await serve(page, 'signUp', (step) =>
      step === 'begin'
        ? json(refusal('ADMISSION_REQUIRED', 'the admission has expired', { gate: GATE }), 403)
        : null,
    );
    await page.goto(`${NODE}/account/${ID}#admission=sig&expires=99`);
    await expect(page.locator('#status')).toContainText('Try the check again');
    await expect(page.locator('#status')).toContainText('go back to the app');
    await expect(page.locator('#cancel')).toHaveText('Back to the app');
    await expect(page.locator('#go')).toBeEnabled();
  } finally {
    await browser.close();
  }
});

test('the admission outlasts a page that has to be loaded again', async () => {
  const browser = await launch();
  try {
    const page = await browser.newPage();
    let loads = 0;
    const begun = [];
    await serve(page, 'signUp', (step, sent) => {
      if (step === 'model')
        return ++loads === 1 ? json(refusal('NOT_CAUGHT_UP', 'the node is behind'), 503) : null;
      if (step === 'begin') begun.push(sent);
      return null;
    });
    await page.goto(`${NODE}/account/${ID}#admission=sig&expires=99`);
    await page.getByRole('button', { name: 'Load again' }).click();
    await expect.poll(() => begun[0]?.admission).toEqual({ signature: 'sig', expiresAt: 99 });
    expect(new URL(page.url()).hash).toBe('');
  } finally {
    await browser.close();
  }
});

test('the page names every app the sign-in may open afterwards', async () => {
  const browser = await launch();
  try {
    const page = await browser.newPage();
    const opens = [
      { package: 'com.test.chat', name: 'Chat' },
      { package: 'com.test.crm', name: null },
    ];
    await serve(page, 'signIn', () => null, opens);
    await page.goto(`${NODE}/account/${ID}`);
    await expect(page.locator('#opens')).toHaveText(
      'Gate test can then also open Chat (com.test.chat), com.test.crm in this browser, without your passkey again.',
    );
  } finally {
    await browser.close();
  }
});

/** The browser's own prompts, answered at once; each is reported to `__asked`, where the test exposes it. */
const browserAnswers = (page, pending = false) =>
  page.addInitScript((pending) => {
    const bytes = () => new Uint8Array(4).fill(1).buffer;
    for (const kind of ['create', 'get'])
      CredentialsContainer.prototype[kind] = async ({ publicKey }) => {
        await window.__asked?.({ kind, algs: publicKey.pubKeyCredParams?.map((p) => p.alg) ?? null });
        if (pending) throw new DOMException('A request is already pending.', 'OperationError');
        return {
          rawId: bytes(),
          response: {
            authenticatorData: bytes(),
            attestationObject: bytes(),
            clientDataJSON: bytes(),
            signature: bytes(),
          },
        };
      };
  }, pending);

/** A sign-up whose passkey must then sign the new account: two prompts in a row. */
const signUpSteps = () => {
  let finishes = 0;
  return (step) => {
    if (step === 'begin')
      return json({
        challengeId: 'c',
        options: {
          challenge: 'AQ',
          rp: { id: 'localhost', name: 'test' },
          user: { id: 'AQ', name: 'n', displayName: 'n' },
          pubKeyCredParams: [
            { type: 'public-key', alg: -8 },
            { type: 'public-key', alg: -7 },
          ],
        },
      });
    if (step !== 'finish') return null;
    finishes += 1;
    return finishes === 1
      ? json({ details: { challengeId: 'd', challenge: 'AQ', rpId: 'localhost', allowCredentials: [] } }, 412)
      : json({ redirect: `${NODE}/gate` });
  };
};

test('a sign-up asks the browser itself for both prompts, for an ES256 passkey', async () => {
  const browser = await launch();
  try {
    const page = await browser.newPage();
    await browserAnswers(page);
    await extensionInTheWay(page);
    const steps = signUpSteps();
    const asked = [];
    await serve(page, 'signUp', (step) => steps(step));
    await page.exposeFunction('__asked', (a) => void asked.push(a));
    await page.goto(`${NODE}/account/${ID}`);
    await page.fill('#name', 'newcomer');
    await page.click('#go');
    await page.waitForURL(`${NODE}/gate`);
    expect(asked).toEqual([
      { kind: 'create', algs: [-7] },
      { kind: 'get', algs: null },
    ]);
  } finally {
    await browser.close();
  }
});

test('a prompt that is still open says how to go on', async () => {
  const browser = await launch();
  try {
    const page = await browser.newPage();
    await browserAnswers(page, true);
    await serve(page, 'signUp', signUpSteps());
    await page.goto(`${NODE}/account/${ID}`);
    await page.fill('#name', 'newcomer');
    await page.click('#go');
    await expect(page.locator('#status')).toContainText('reload this page');
    await expect(page.locator('#go')).toBeEnabled();
  } finally {
    await browser.close();
  }
});

test('a passkey made inside an app points the person back to the app, not to a new account', async () => {
  const browser = await launch();
  try {
    const page = await browser.newPage();
    await page.addInitScript(() => {
      const bytes = () => new Uint8Array(4).fill(1).buffer;
      CredentialsContainer.prototype.get = async () => ({
        rawId: bytes(),
        response: { authenticatorData: bytes(), clientDataJSON: bytes(), signature: bytes() },
      });
    });
    await serve(page, 'signIn', (step) => {
      if (step === 'begin')
        return json({
          challengeId: 'c',
          options: { challenge: 'AQ', rpId: 'localhost', userVerification: 'preferred', timeout: 1000 },
        });
      if (step === 'finish')
        return json(refusal('UNAUTHENTICATED', SITE_PASSKEY, { reason: 'SITE_PASSKEY' }), 401);
      return null;
    });
    await page.goto(`${NODE}/account/${ID}`);
    await expect(page.locator('#go-label')).toBeVisible();
    await page.click('#go');
    await expect(page.locator('#status')).toContainText('go back to the app');
    await expect(page.locator('#status')).not.toContainText('Create account');
    await expect(page.locator('#cancel')).toHaveText('Back to the app');
  } finally {
    await browser.close();
  }
});
