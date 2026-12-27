import fs from 'node:fs';
import path from 'node:path';
import { expect, test } from '@playwright/test';
import { launch } from '../support/browser.mjs';
import { ROOT } from '../support/env.mjs';

// The pages' scripts against a node answered here, whose first answer is a refusal.
const NODE = 'http://localhost:9';

function pageHtml(dir) {
  const read = (f) => fs.readFileSync(path.join(ROOT, 'crates/node/src', f), 'utf8');
  return read(`${dir}/page.html`)
    .replace('/*STYLE*/', () => read(`${dir}/page.css`))
    .replace('/*SCRIPT*/', () => `${read('consent_page/common.js')}\n${read(`${dir}/page.js`)}`);
}

/** Serve the page `at`, whose model is refused with `status`; the times it was asked for. */
async function serve(page, at, dir, status, body = { error: 'REFUSED', message: 'said by the node' }) {
  const asked = [];
  await page.route(`${NODE}/**`, (route) => {
    const { pathname } = new URL(route.request().url());
    if (pathname === at) return route.fulfill({ contentType: 'text/html', body: pageHtml(dir) });
    asked.push(pathname);
    return route.fulfill({
      status,
      contentType: 'application/json',
      body: typeof body === 'string' ? body : JSON.stringify(body),
    });
  });
  return asked;
}

for (const [at, dir, nothing] of [
  ['/consent/1.again', 'consent_page', 'Nothing to approve here'],
  ['/account/1.again', 'account_page', 'Nothing to do here'],
]) {
  test(`${dir}: a node that cannot answer now is asked again on a click, and only then`, async () => {
    const browser = await launch();
    try {
      const page = await browser.newPage();
      const asked = await serve(page, at, dir, 503);
      await page.goto(NODE + at);
      await expect(page.locator('#headline')).toHaveText('Try again in a moment');
      await expect(page.locator('#status')).toContainText('said by the node');
      await expect(page.locator('#actions button')).toHaveCount(1);
      await page.waitForTimeout(3000);
      expect(asked).toEqual([`${at}/model`]);
      await page.getByRole('button', { name: 'Load again' }).click();
      await expect.poll(() => asked).toEqual([`${at}/model`, `${at}/model`]);
    } finally {
      await browser.close();
    }
  });

  test(`${dir}: a 503 that is no JSON offers to load again too`, async () => {
    const browser = await launch();
    try {
      const page = await browser.newPage();
      await serve(page, at, dir, 503, '<html>busy</html>');
      await page.goto(NODE + at);
      await expect(page.locator('#headline')).toHaveText('Try again in a moment');
      await expect(page.getByRole('button', { name: 'Load again' })).toBeVisible();
    } finally {
      await browser.close();
    }
  });

  test(`${dir}: a request that is gone offers no button`, async () => {
    const browser = await launch();
    try {
      const page = await browser.newPage();
      await serve(page, at, dir, 404);
      await page.goto(NODE + at);
      await expect(page.locator('#headline')).toHaveText(nothing);
      await expect(page.locator('#actions')).toBeHidden();
    } finally {
      await browser.close();
    }
  });
}
