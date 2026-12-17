import fs from 'node:fs';
import path from 'node:path';
import { expect, test } from '@playwright/test';
import { launch } from '../support/browser.mjs';
import { ROOT } from '../support/env.mjs';

// The account page's script against a node answered here: a sign-up gate the deployment names
// after the page read its model reaches the page through the begin's `403 ADMISSION_REQUIRED`,
// and the next click goes to the gate.
const NODE = 'http://localhost:9';
const ID = '1.gate-named-late';
const GATE = `${NODE}/gate?request=${ID}`;

function pageHtml() {
  const dir = path.join(ROOT, 'crates/node/src/account_page');
  const read = (f) => fs.readFileSync(path.join(dir, f), 'utf8');
  return read('page.html').replace('/*STYLE*/', read('page.css')).replace('/*SCRIPT*/', read('page.js'));
}

test('a gate named after the page read its model sends the next click to the gate', async () => {
  const browser = await launch();
  try {
    const page = await browser.newPage();
    const json = (body, status = 200) => ({
      status,
      contentType: 'application/json',
      body: JSON.stringify(body),
    });
    await page.route(`${NODE}/**`, (route) => {
      const url = new URL(route.request().url());
      if (url.pathname === `/account/${ID}`) {
        return route.fulfill({ status: 200, contentType: 'text/html', body: pageHtml() });
      }
      if (url.pathname === `/account/${ID}/model`) {
        return route.fulfill(
          json({
            gate: null,
            requestId: ID,
            mode: 'signUp',
            app: { package: 'com.test.gate', name: 'Gate test', returnOrigin: 'http://app.localhost:9' },
            cluster: 'test',
            rpId: 'localhost',
            name: '',
            invited: false,
            expiresAt: Math.floor(Date.now() / 1000) + 600,
          }),
        );
      }
      if (url.pathname === `/account/${ID}/begin`) {
        return route.fulfill(
          json(
            {
              error: 'ADMISSION_REQUIRED',
              message: 'this deployment takes new accounts through its gate first',
              details: { gate: GATE },
            },
            403,
          ),
        );
      }
      if (url.pathname === '/gate')
        return route.fulfill({ status: 200, contentType: 'text/html', body: 'gate' });
      return route.fulfill({ status: 404, body: '' });
    });

    await page.goto(`${NODE}/account/${ID}`);
    await expect(page.locator('#go-label')).toHaveText('Continue');
    await page.click('#go');
    await page.waitForURL(GATE);
  } finally {
    await browser.close();
  }
});
