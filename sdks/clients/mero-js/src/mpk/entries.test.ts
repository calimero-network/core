import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

import { describe, expect, it } from 'vitest';

// The wasm is ~0.5 MB: only `./mpk` may carry it. Run after `pnpm build`.
const read = (path: string) => readFileSync(fileURLToPath(new URL(path, import.meta.url)));
const MARKER = read('./verify.wasm').subarray(0, 96).toString('base64'); // how esbuild embeds it
const MAIN = ['index.mjs', 'index.cjs', 'index.browser.mjs', 'runtime.mjs', 'runtime.cjs', 'runtime.browser.mjs'];

describe('the wasm is only in the mpk entry', () => {
  it.each(['mpk.mjs', 'mpk.cjs'])('%s carries it', (file) => {
    expect(read(`../../dist/${file}`).includes(MARKER)).toBe(true);
  });

  it.each(MAIN)('%s does not', (file) => {
    expect(read(`../../dist/${file}`).includes(MARKER)).toBe(false);
  });
});
