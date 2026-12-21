import { expect, test } from '@playwright/test';
import { appShell, launch, newcomer } from '../support/browser.mjs';
import { newAccount } from '../support/ctl.mjs';
import { install, label } from '../support/packages.mjs';

// An app's user signs up on the node's account page: the passkey is made there, on the node's
// own origin, and the app gets back a session for its package, sealed to a key only it holds.
const pkg = 'com.test.account-page';

test.beforeAll(() => {
  install(newAccount('publisher'), { pkg, version: '1.0.0', tag: 'account-page' });
});

/** On the app's page: make the holder and seal keys, ask for an account page, keep the seal key. */
async function askAccountPage(app) {
  await app.p.page.goto(app.back);
  const made = await app.p.page.evaluate(
    async ({ pkg, port }) => {
      const b64 = (b) =>
        btoa(String.fromCharCode(...new Uint8Array(b)))
          .replace(/\+/g, '-')
          .replace(/\//g, '_')
          .replace(/=+$/, '');
      const holder = await crypto.subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, false, ['sign']);
      const seal = await crypto.subtle.generateKey({ name: 'ECDH', namedCurve: 'P-256' }, true, [
        'deriveBits',
      ]);
      sessionStorage.setItem('seal', JSON.stringify(await crypto.subtle.exportKey('jwk', seal.privateKey)));
      const c = new Mero.CalimeroClient({ baseUrl: `http://127.0.0.1:${port}`, policy: { allowMock: true } });
      return c.deployments.accountPageCreate({
        package: pkg,
        returnTo: location.href,
        holderKey: b64(await crypto.subtle.exportKey('raw', holder.publicKey)),
        sealKey: b64(await crypto.subtle.exportKey('raw', seal.publicKey)),
        mode: 'signUp',
        name: 'newcomer',
      });
    },
    { pkg, port: app.port },
  );
  return { ...made, url: made.url.replace('//127.0.0.1:', '//localhost:') };
}

/** Back on the app's page: open the box in the fragment with the kept seal key. */
function openBox(page) {
  return page.evaluate(async () => {
    const unb64 = (s) =>
      Uint8Array.from(atob(s.replace(/-/g, '+').replace(/_/g, '/')), (c) => c.charCodeAt(0));
    const q = new URLSearchParams(location.hash.slice(1));
    const box = unb64(q.get('box'));
    const jwk = JSON.parse(sessionStorage.getItem('seal'));
    const ours = await crypto.subtle.importKey('jwk', jwk, { name: 'ECDH', namedCurve: 'P-256' }, false, [
      'deriveBits',
    ]);
    const epk = await crypto.subtle.importKey(
      'raw',
      box.slice(0, 65),
      { name: 'ECDH', namedCurve: 'P-256' },
      false,
      [],
    );
    const shared = await crypto.subtle.deriveBits({ name: 'ECDH', public: epk }, ours, 256);
    const hk = await crypto.subtle.importKey('raw', shared, 'HKDF', false, ['deriveKey']);
    const key = await crypto.subtle.deriveKey(
      {
        name: 'HKDF',
        hash: 'SHA-256',
        salt: new Uint8Array(),
        info: new TextEncoder().encode('calimero.account-page.v1'),
      },
      hk,
      { name: 'AES-GCM', length: 256 },
      false,
      ['decrypt'],
    );
    const plain = await crypto.subtle.decrypt(
      { name: 'AES-GCM', iv: box.slice(65, 77), additionalData: new TextEncoder().encode(q.get('state')) },
      key,
      box.slice(77),
    );
    return JSON.parse(new TextDecoder().decode(plain));
  });
}

test('a newcomer signs up on the account page and the app opens the session it hands back', async () => {
  const browser = await launch();
  try {
    const me = await newcomer(browser);
    const app = await appShell(me, { label: label(pkg) });
    const made = await askAccountPage(app);
    await me.page.goto(made.url);
    await expect(me.page.locator('#headline')).toContainText('Create your account');
    await expect(me.page.locator('#name')).toHaveValue('newcomer');
    await me.page.waitForLoadState('networkidle');
    await me.page.click('#go');
    // The confirmation may want one more tap, as a browser asks for a prompt close to its click.
    const setup = me.page.locator('#setup');
    const again = me.page.locator('#go-label', { hasText: 'Confirm with your passkey' });
    await Promise.race([setup.waitFor(), again.waitFor().then(() => me.page.click('#go'))]);
    await setup.waitFor();
    // Before handing back: a recovery code, approved with the passkey just made, shown once.
    await expect(me.page.locator('#headline')).toHaveText('Account created');
    await me.page.click('#recovery-go');
    await expect(me.page.locator('#recovery-code')).toHaveText(/\S{16,}/);
    await expect(me.page.locator('#setup-recovery')).toHaveClass(/ok/);
    const back = me.page.waitForURL(/\.localhost:\d+\/1\.0\.0\/#state=/);
    await me.page.click('#continue');
    await back;
    const opened = await openBox(me.page);
    expect(opened.package).toBe(pkg);
    expect(opened.accountId).toBeTruthy();
    const claims = JSON.parse(Buffer.from(opened.sessionToken.split('.')[1], 'base64url').toString());
    expect(claims.app).toBe(pkg);
    const { credentials } = await me.cdp.send('WebAuthn.getCredentials', {
      authenticatorId: me.authenticatorId,
    });
    expect(credentials.map((c) => c.rpId)).toEqual(['localhost']);
  } finally {
    await browser.close();
  }
});

test('a name typed just before the click begins one ceremony, and the sign-up goes through', async () => {
  const browser = await launch();
  try {
    const me = await newcomer(browser);
    const app = await appShell(me, { label: label(pkg) });
    const made = await askAccountPage(app);
    await me.page.goto(made.url);
    await expect(me.page.locator('#name')).toHaveValue('newcomer');
    await me.page.waitForLoadState('networkidle');
    let begins = 0;
    me.page.on('request', (r) => {
      if (r.method() === 'POST' && r.url().endsWith('/begin')) begins += 1;
    });
    // Typing and clicking at once: leaving the field begins a ceremony with the new name, and the
    // click must wait for that one, not begin a second the passkey might answer instead.
    await me.page.fill('#name', 'renamed');
    await me.page.click('#go');
    const setup = me.page.locator('#setup');
    const again = me.page.locator('#go-label', { hasText: 'Confirm with your passkey' });
    await Promise.race([setup.waitFor(), again.waitFor().then(() => me.page.click('#go'))]);
    await setup.waitFor();
    await expect(me.page.locator('#headline')).toHaveText('Account created');
    expect(begins).toBe(1);
  } finally {
    await browser.close();
  }
});
