import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import { expect, test } from '@playwright/test';
import { appPage, askConsent, launch, person } from '../support/browser.mjs';
import { ctl, newAccount } from '../support/ctl.mjs';
import { HERE, ports, runDir } from '../support/env.mjs';
import { install, label } from '../support/packages.mjs';

// What the browser does with the `frame-ancestors` the node sends: a page the release marks
// (`frontend.embed`) is framed, on its instance's route, by the websites the instance's owner
// listed and by nothing else, and only while its organization allows embedding
// (https://calimero-network.github.io/core/build/guides/frontends/#pages-other-websites-may-frame).
// The websites are `https://` origins the test serves itself; the frame is the node's
// `http://<label>.localhost:PORT`, which Chromium trusts as it does `https`.
test.describe.configure({ mode: 'serial' });

const pkg = 'com.test.embed';
const LISTED = 'https://shop.example.com';
const UNLISTED = 'https://other.example.com';
let owner;
let app;
let browser;

/** The release's crate: `frontend-embed` marks `embed.html`, and nothing else, for framing. */
function crateDir() {
  const dir = path.join(runDir(), 'embed-crate');
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'Cargo.toml'),
    [
      '[package]',
      'name = "embed"',
      'version = "1.0.0"',
      '',
      '[package.metadata.calimero]',
      'frontend-embed = ["embed.html"]',
      '',
    ].join('\n'),
  );
  return dir;
}

test.beforeAll(async () => {
  owner = newAccount('embedder');
  const frontend = path.join(HERE, 'embed-frontend');
  install(owner, { pkg, version: '1.0.0', tag: 'embed', extra: [crateDir(), '--frontend', frontend] });
  app = ctl(owner, ['instance', 'create', '--name', 'shop', '--package', pkg]).appId;
  ctl(owner, ['instance', 'embed-sites', app, '--site', LISTED], { passkey: true });
  await expect.poll(embedSites).toEqual([LISTED]);
  browser = await launch();
});

test.afterAll(async () => {
  await browser?.close();
});

/** `file` of the instance on its route, on the package's own host (node 1, which meroctl asks). */
const instanceUrl = (file) => `http://${label(pkg)}.localhost:${ports()[0]}/app/${app}/${file}`;

/** The websites node 1 says may frame the instance's pages (Node resolves no `*.localhost`). */
const embedSites = () =>
  new Promise((ok, fail) => {
    const url = new URL(instanceUrl('.well-known/calimero.json'));
    http
      .get({ host: '127.0.0.1', port: url.port, path: url.pathname, headers: { host: url.host } }, (res) => {
        let body = '';
        res.on('data', (c) => (body += c));
        res.on('end', () => ok(JSON.parse(body).embedSites));
      })
      .on('error', fail);
  });

/**
 * A page of `website` whose `<iframe>` loads `src`. The website answers every path with the
 * same page, which keeps the messages its frame posts it (`window.replies`); `refusals` gets
 * each refusal to frame Chromium reports to the page.
 */
async function framed(website, src) {
  const ctx = await browser.newContext();
  await ctx.route(`${website}/**`, (route) =>
    route.fulfill({
      status: 200,
      contentType: 'text/html',
      body: `<!doctype html><title>website</title><iframe id="f"></iframe><script>
        const f = document.getElementById('f');
        window.replies = [];
        addEventListener('message', (e) => {
          if (e.source === f.contentWindow) window.replies.push({ origin: e.origin, data: e.data });
        });
        window.loaded = new Promise((ok) => (f.onload = ok));
        f.src = new URLSearchParams(location.search).get('src');
      </script>`,
    }),
  );
  const page = await ctx.newPage();
  const refusals = [];
  page.on('console', (m) => {
    if (REFUSED.test(m.text())) refusals.push(m.text());
  });
  await page.goto(`${website}/?src=${encodeURIComponent(src)}`);
  await page.evaluate(() => window.loaded);
  const frame = page.frames().find((f) => f !== page.mainFrame());
  /** Post `hello` to the frame, for its origin, and answer what it sent back so far. */
  const hello = () =>
    page.evaluate((origin) => {
      document.getElementById('f').contentWindow.postMessage('hello', origin);
      return window.replies;
    }, new URL(src).origin);
  return { ctx, page, frame, refusals, hello };
}

/** How Chromium reports a refused frame: its `frame-ancestors`, or `X-Frame-Options`. */
const REFUSED = /Content Security Policy directive: "frame-ancestors|X-Frame-Options/;

/** The frame was refused: Chromium said so, showed its error page, and none of the page ran. */
async function expectRefused(f) {
  await expect.poll(() => f.refusals.length).toBeGreaterThan(0);
  expect(f.frame.url()).toMatch(/^chrome-error:/);
  expect(await f.frame.locator('#state').count()).toBe(0);
  expect(await f.hello()).toEqual([]);
}

test('a listed website frames a marked page, its files load, and the two exchange messages', async () => {
  const f = await framed(LISTED, instanceUrl('embed.html'));
  try {
    await expect.poll(async () => (await f.hello()).length).toBeGreaterThan(0);
    const [reply] = await f.hello();
    expect(reply.origin).toBe(new URL(instanceUrl('')).origin);
    expect(reply.data).toEqual({ page: 'embed', got: 'hello', embedSites: [LISTED] });
    // The page's own script and stylesheet, relative URLs redirected to its release, ran.
    const state = f.frame.locator('#state');
    await expect(state).toHaveText(`framed by ${LISTED}`);
    expect(await state.evaluate((el) => getComputedStyle(el).color)).toBe('rgb(0, 128, 0)');
    expect(f.refusals).toEqual([]);
  } finally {
    await f.ctx.close();
  }
});

test('a website the owner did not list is refused the same page', async () => {
  const f = await framed(UNLISTED, instanceUrl('embed.html'));
  try {
    await expectRefused(f);
  } finally {
    await f.ctx.close();
  }
});

test('a page the release does not mark is refused even to the listed website', async () => {
  const f = await framed(LISTED, instanceUrl('other.html'));
  try {
    await expectRefused(f);
  } finally {
    await f.ctx.close();
  }
});

test('the consent page refuses every frame, the listed website included', async () => {
  const me = await person(browser, owner);
  try {
    const made = await askConsent(await appPage(me, { label: label(pkg) }), {
      kind: 'install',
      subject: { package: pkg, version: '1.0.0', name: 'framed' },
    });
    const f = await framed(LISTED, made.url);
    try {
      await expectRefused(f);
    } finally {
      await f.ctx.close();
    }
  } finally {
    await me.ctx.close();
  }
});

test('with embedding off in its organization, the listed website is refused too', async () => {
  const org = ctl(owner, ['instance', 'get', app]).org;
  ctl(owner, ['raw', 'post', `orgs/${org}/settings`, '{"allowEmbedding":false}'], { passkey: true });
  // The setting as node 1 reads it; what it serves is the browser's to judge.
  await expect.poll(() => ctl(owner, ['instance', 'embed-sites', app]).allowEmbedding).toBe(false);
  const f = await framed(LISTED, instanceUrl('embed.html'));
  try {
    await expectRefused(f);
  } finally {
    await f.ctx.close();
  }
});
