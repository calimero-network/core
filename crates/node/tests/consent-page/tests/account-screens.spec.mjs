import { expect, test } from '@playwright/test';
import { advanceCounter, launch, person } from '../support/browser.mjs';
import { ctl, newAccount } from '../support/ctl.mjs';
import { ports } from '../support/env.mjs';
import { install } from '../support/packages.mjs';

// The account screens on the node (`GET /account`): the person signs in with their passkey on
// the node's own origin and sees their passkeys, recovery code, organizations and apps; every
// change asks the passkey there.
const pkg = 'com.test.account-screens';

test('the account screens list what is the person\'s and set a recovery code with the passkey', async () => {
  const owner = newAccount('screens');
  install(owner, { pkg, version: '1.0.0', tag: 'account-screens' });
  const appId = ctl(owner, ['instance', 'create', '--name', 'screens', '--package', pkg]).appId;

  const browser = await launch();
  try {
    const me = await person(browser, owner);
    const response = await me.page.goto(`http://localhost:${ports()[0]}/account`);
    const csp = response.headers()['content-security-policy'];
    expect(csp).toContain("frame-ancestors 'none'");
    expect(csp).toMatch(/script-src 'sha256-/);
    expect(response.headers()['cache-control']).toBe('no-store');

    await advanceCounter(me);
    await me.page.click('#go');
    await me.page.locator('#screens').waitFor();
    await expect(me.page.locator('#headline')).toHaveText(owner.name);
    await expect(me.page.locator('#passkeys li')).toHaveCount(1);
    await expect(me.page.locator('#recovery-t')).toHaveText('No recovery code yet');
    await expect(me.page.locator('#apps')).toContainText('screens');
    await expect(me.page.locator(`[data-testid="export-${appId}"]`)).toBeVisible();

    await advanceCounter(me);
    await me.page.click('#recovery-go');
    await expect(me.page.locator('#recovery-code')).toHaveText(/\S{16,}/);
    await expect(me.page.locator('#recovery-t')).toHaveText('A recovery code is set');

    await me.page.click('#signout');
    await me.page.locator('#signin').waitFor();
  } finally {
    await browser.close();
  }
});
