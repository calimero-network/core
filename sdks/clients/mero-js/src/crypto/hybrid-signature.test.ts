import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

import { describe, expect, it } from 'vitest';

import { fromHex } from './internal.js';
import { HYBRID_PUBLIC_KEY_BYTES, HYBRID_SIGNATURE_BYTES, verifyHybrid } from './hybrid-signature.js';

// A copy of core's crates/identity/tests/fixtures/hybrid-signature-v1.json, which core's
// `hybrid_vector` test holds this copy to.
const vector = JSON.parse(
  readFileSync(fileURLToPath(new URL('./hybrid-signature-v1.json', import.meta.url)), 'utf8'),
) as Record<string, string>;

describe('hybrid signature', () => {
  const key = fromHex(vector.publicKey, 'key', HYBRID_PUBLIC_KEY_BYTES);
  const message = fromHex(vector.message, 'message', vector.message.length / 2);
  const signature = fromHex(vector.signature, 'signature', HYBRID_SIGNATURE_BYTES);

  it("verifies core's vector, and only with both halves", async () => {
    expect(await verifyHybrid(key, message, signature)).toBe(true);
    for (const at of [3, 64 + 100]) {
      const spoiled = signature.slice();
      spoiled[at] ^= 1;
      expect(await verifyHybrid(key, message, spoiled)).toBe(false);
    }
    expect(await verifyHybrid(key, message.slice(1), signature)).toBe(false);
    expect(await verifyHybrid(key, message, signature.subarray(0, 64))).toBe(false);
  });
});
