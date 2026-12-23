import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { expect, test } from '@playwright/test';
import { advanceCounter, launch, person, shoot } from '../support/browser.mjs';
import { ctl, newAccount } from '../support/ctl.mjs';
import { ports, runDir } from '../support/env.mjs';
import { install } from '../support/packages.mjs';

// The account screens on the node (`GET /account`): the person signs in with their passkey on
// the node's own origin and sees their passkeys, recovery code, organizations and apps; every
// change asks the passkey there.
const pkg = 'com.test.account-screens';

test("the account screens list what is the person's and set a recovery code with the passkey", async () => {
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

// A joint account's two members each approve the same export: one with a signing key a shell
// command holds, as a KMS's would be, one on the account screens. Neither alone gets the data.
test('a joint account exports once one member signs with a key and the other approves on the page', async () => {
  const host = newAccount('host');
  const partner = newAccount('partner');
  const name = 'joint-screens';
  const jointPkg = `${pkg}-joint`;
  install(host, { pkg: jointPkg, version: '1.0.0', tag: 'account-screens-joint' });
  const org = ctl(host, ['org', 'create', name]).orgId;
  const { token } = ctl(host, ['org', 'invite', org], { passkey: true });
  ctl(partner, ['org', 'join', token]);
  const appId = ctl(host, ['instance', 'create', '--name', name, '--package', jointPkg, '--org', org]).appId;

  const pem = path.join(runDir(), 'joint.pem');
  const pub = path.join(runDir(), 'joint.pub');
  execFileSync('openssl', ['ecparam', '-name', 'prime256v1', '-genkey', '-noout', '-out', pem]);
  execFileSync('openssl', ['ec', '-in', pem, '-pubout', '-out', pub], { stdio: 'pipe' });
  const signer = ['--signer', `openssl dgst -sha256 -sign '${pem}' | base64`];
  const make = ['joint', 'create', name, '--member', partner.id, '--key', pub, ...signer];
  const joint = ctl(host, make, { passkey: true }).accountId;

  const browser = await launch();
  try {
    const p = await person(browser, partner);
    await p.page.goto(`http://localhost:${ports()[0]}/account`);
    await advanceCounter(p);
    await p.page.click('#go');
    await p.page.locator('#screens').waitFor();
    await advanceCounter(p);
    await p.page.click(`[data-testid="joint-accept-${joint}"]`);
    await expect(p.page.locator(`[data-testid="joint-accept-${joint}"]`)).toHaveCount(0);
    await expect(p.page.locator('#joint')).toContainText(host.id);

    ctl(host, ['org', 'members', 'add', org, joint, '--role', 'owner'], { passkey: true });
    ctl(host, ['instance', 'transfer', appId, joint], { passkey: true });
    const out = path.join(runDir(), 'joint-export');
    const take = ['joint', 'export', joint, appId, '--out', out, ...signer];
    const asked = ctl(host, take);
    expect(asked).toMatchObject({ done: false, approvedBy: [host.id], needed: 1 });
    expect(fs.existsSync(path.join(out, 'manifest.json'))).toBe(false);

    await p.page.reload();
    await advanceCounter(p);
    await p.page.click('#go');
    const waiting = p.page.locator('#joint li', { hasText: 'Export all of' });
    await expect(waiting).toContainText(`${name} to ${host.name}`);
    await expect(waiting).toContainText(`App ${appId}. Receiver ${host.id}.`);
    await shoot(p, 'account-screens-joint');
    await advanceCounter(p);
    await waiting.getByRole('button', { name: 'Approve' }).click();
    await expect(waiting).toContainText('can now carry it out');

    expect(ctl(host, take)).toMatchObject({ complete: true });
    expect(fs.existsSync(path.join(out, 'manifest.json'))).toBe(true);
  } finally {
    await browser.close();
  }
});
