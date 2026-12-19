import { expect, test } from '@playwright/test';
import { appShell, launch, newcomer } from '../support/browser.mjs';
import { ctl, newAccount } from '../support/ctl.mjs';
import { install, label } from '../support/packages.mjs';

// A web app opens in one call (mero-js `openApp`): the newcomer signs up on the node's account
// page in a popup, and with no instance yet approves the install sheet there, from the app's
// deployment; the app gets the instance back.
const pkg = 'com.test.open-app';
let deployment;

test.beforeAll(() => {
  const developer = newAccount('developer');
  install(developer, { pkg, version: '1.0.0', tag: 'open-app' });
  deployment = ctl(developer, ['deployment', 'create', 'open-app', '--owner', 'account'], {
    passkey: true,
  }).id;
  ctl(developer, ['deployment', 'offer', deployment, 'open-app', '1.0.0', '--package', pkg], {
    passkey: true,
  });
});

/** The node's pages under the cluster's rp-id: its `127.0.0.1` URLs, opened on `localhost`. */
async function onNodeHost(ctx) {
  await ctx.route(/\/\/127\.0\.0\.1:\d+\/(account|consent)\/\d+\./, (route) => {
    if (!route.request().isNavigationRequest()) return route.continue();
    return route.fulfill({
      status: 302,
      headers: { location: route.request().url().replace('//127.0.0.1:', '//localhost:') },
    });
  });
}

/** A virtual authenticator in `page` (a popup gets none of its opener's). */
async function authenticator(ctx, page) {
  const cdp = await ctx.newCDPSession(page);
  await cdp.send('WebAuthn.enable');
  await cdp.send('WebAuthn.addVirtualAuthenticator', {
    options: {
      protocol: 'ctap2',
      transport: 'internal',
      hasResidentKey: true,
      hasUserVerification: true,
      isUserVerified: true,
      automaticPresenceSimulation: true,
    },
  });
}

test('openApp signs a newcomer up on the node page and installs from the deployment', async () => {
  const browser = await launch();
  try {
    const me = await newcomer(browser);
    await onNodeHost(me.ctx);
    const app = await appShell(me, { label: label(pkg) });
    await me.page.goto(app.back);
    const popup = me.page.waitForEvent('popup');
    await me.page.evaluate(
      ({ port, pkg, deployment }) => {
        const c = new Mero.CalimeroClient({
          baseUrl: `http://127.0.0.1:${port}`,
          policy: { allowMock: true },
          holder: Mero.holderFromKeyPair(Mero.generateHolderKeyPair()),
        });
        window.result = c.openApp({
          package: pkg,
          deployment,
          mode: 'signUp',
          name: 'newcomer',
          display: 'popup',
        });
      },
      { port: app.port, pkg, deployment },
    );
    const page = await popup;
    await authenticator(me.ctx, page);

    // The account page, on the node's origin: the passkey is made there.
    await expect(page.locator('#headline')).toContainText('Create your account', { timeout: 20_000 });
    await page.waitForLoadState('networkidle');
    await page.click('#go');
    const setup = page.locator('#setup');
    const again = page.locator('#go-label', { hasText: 'Confirm with your passkey' });
    await Promise.race([setup.waitFor(), again.waitFor().then(() => page.click('#go'))]);
    await setup.waitFor();
    await page.click('#continue');

    // No instance yet: the same popup goes on to the install sheet, approved with that passkey.
    await page.waitForURL(/\/consent\//, { timeout: 20_000 });
    await page.waitForSelector('#approve:not([disabled])');
    await page.click('#approve');

    const result = await me.page.evaluate(() => window.result);
    expect(result.status).toBe('ready');
    expect(result.signedUp).toBe(true);
    expect(result.installed).toBeTruthy();
    expect(result.instances.map((i) => i.appId)).toContain(result.installed);
  } finally {
    await browser.close();
  }
});
