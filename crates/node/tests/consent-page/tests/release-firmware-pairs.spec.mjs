import fs from 'node:fs';
import path from 'node:path';
import { expect, test } from '@playwright/test';
import { launch } from '../support/browser.mjs';
import { ROOT } from '../support/env.mjs';

// A release with published measurements needs mero-tee's signed files, so the model is answered here.
const NODE = 'http://localhost:9';
const ID = '1.firmware';
const hex = (c) => c.repeat(96);

function pageHtml() {
  const dir = path.join(ROOT, 'crates/node/src/consent_page');
  const read = (f) => fs.readFileSync(path.join(dir, f), 'utf8');
  return read('page.html')
    .replace('/*STYLE*/', read('page.css'))
    .replace('/*SCRIPT*/', () => `${read('common.js')}\n${read('page.js')}`);
}

/** The register rows the page shows for a release publishing `profile`. */
async function registerRows(profile) {
  const model = {
    kind: 'release',
    status: 'pending',
    title: 'Allow a new secure server version',
    expiresAt: Math.floor(Date.now() / 1000) + 600,
    release: {
      version: '2.0.0',
      profile: 'locked-read-only',
      links: {},
      measurements: { policyDigest: hex('f'), profiles: { 'locked-read-only': profile } },
    },
  };
  const browser = await launch();
  try {
    const page = await browser.newPage();
    await page.route(`${NODE}/**`, (route) => {
      const { pathname } = new URL(route.request().url());
      if (pathname === `/consent/${ID}`) return route.fulfill({ contentType: 'text/html', body: pageHtml() });
      if (pathname === `/consent/${ID}/model`) return route.fulfill({ json: model });
      return route.fulfill({ status: 404, body: '' });
    });
    await page.goto(`${NODE}/consent/${ID}`);
    await page.locator('#tech > summary').click();
    const list = page.locator('h3:text("Registers, profile locked-read-only") + dl');
    await expect(list).toBeVisible();
    return await list
      .locator('div')
      .evaluateAll((rows) => rows.map((r) => [r.children[0].textContent, r.children[1].textContent]));
  } finally {
    await browser.close();
  }
}

const image = { rtmr1: [hex('1')], rtmr2: [hex('2')], rtmr3: [hex('3')] };
const imageRows = [
  ['RTMR1', hex('1')],
  ['RTMR2', hex('2')],
  ['RTMR3', hex('3')],
];

test('a release with firmware pairs shows which MRTD goes with which RTMR0', async () => {
  const rows = await registerRows({
    firmware: [
      [hex('a'), hex('b')],
      [hex('c'), hex('d')],
    ],
    mrtd: [hex('a'), hex('c')],
    rtmr0: [hex('b'), hex('d')],
    ...image,
  });
  expect(rows).toEqual([
    ['MRTD, firmware 1', hex('a')],
    ['RTMR0, firmware 1', hex('b')],
    ['MRTD, firmware 2', hex('c')],
    ['RTMR0, firmware 2', hex('d')],
    ...imageRows,
  ]);
});

test('a release without firmware pairs shows each register once', async () => {
  const rows = await registerRows({ mrtd: [hex('a'), hex('c')], rtmr0: [hex('b')], ...image });
  expect(rows).toEqual([['MRTD', `${hex('a')} ${hex('c')}`], ['RTMR0', hex('b')], ...imageRows]);
});
