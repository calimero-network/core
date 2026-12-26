import fs from 'node:fs';
import path from 'node:path';
import { expect, test } from '@playwright/test';
import { launch } from '../support/browser.mjs';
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
async function serve(page, mode, answer) {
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

test('a passkey made inside an app points the person back to the app, not to a new account', async () => {
  const browser = await launch();
  try {
    const page = await browser.newPage();
    await page.addInitScript(() => {
      const bytes = () => new Uint8Array(4).fill(1).buffer;
      navigator.credentials.get = async () => ({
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
