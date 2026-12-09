import { readdirSync, readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

import { describe, expect, it } from 'vitest';

// The tests run the built entry, as a consumer gets it: `pnpm build` first.
const { verifyPackage } = (await import('../../dist/mpk.mjs')) as typeof import('./index.js');

const VECTORS = fileURLToPath(new URL('../../../../../crates/bundle/tests/conformance/', import.meta.url));
const RUNTIME = '1.0.0-rc.44'; // a real release: a pre-release must parse, never be split into integers
const names = readdirSync(VECTORS)
  .filter((file) => file.endsWith('.mpk'))
  .map((file) => file.slice(0, -'.mpk'.length))
  .sort();

describe('verifyPackage on the conformance vectors', () => {
  it('finds the vectors', () => {
    expect(names.length).toBeGreaterThanOrEqual(15);
  });

  it.each(names)('%s', async (name) => {
    const expected = JSON.parse(readFileSync(`${VECTORS}${name}.expected.json`, 'utf8'));
    const verdict = await verifyPackage(readFileSync(`${VECTORS}${name}.mpk`), RUNTIME);
    expect(verdict.ok, JSON.stringify(verdict)).toBe(expected.verdict === 'accept');
    if (!verdict.ok) expect((verdict as { reason: string }).reason).toContain(expected.reason);
  });
});

describe('the runtime version', () => {
  const tooNew = readFileSync(`${VECTORS}refuse-runtime-too-new.mpk`); // needs 999.0.0

  it('compares a pre-release as semver', async () => {
    const before = await verifyPackage(tooNew, '999.0.0-rc.1');
    expect(before).toMatchObject({ ok: false });
    const after = await verifyPackage(tooNew, '999.0.1-rc.1');
    expect(after).toEqual({ ok: true });
  });

  it('refuses a runtime that is not semver', async () => {
    const verdict = await verifyPackage(tooNew, '1.0');
    expect(verdict).toMatchObject({ ok: false });
    expect((verdict as { reason: string }).reason).toContain('invalid runtime version');
  });
});
