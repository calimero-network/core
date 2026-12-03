import { readFileSync } from 'node:fs';

import { describe, expect, it } from 'vitest';

import { verifyHybrid } from '../crypto/hybrid-signer.js';
import { b64url, fromB64url } from '../runtime/passkey.js';
import {
  parseRecoverySeed,
  recoveryHybridPublicKey,
  recoveryMessage,
  recoveryMessageV2,
  recoveryPublicKey,
  recoverySeedText,
  signRecovery,
  signRecoveryV2,
} from './recovery-key.js';

// A copy of core's crates/identity/tests/fixtures/org-recovery-v2.json, which core's
// `the_v2_wire_bytes_are_pinned_for_the_clients` writes.
const v2 = JSON.parse(readFileSync(new URL('./fixtures/org-recovery-v2.json', import.meta.url), 'utf8')) as Record<string, string>;

describe('recovery key', () => {
  // Pinned in core: `calimero_identity::recovery::the_wire_bytes_are_pinned_for_the_clients`.
  const seed = new Uint8Array(32).fill(1);

  it('derives and signs the bytes core verifies', async () => {
    expect(new TextDecoder().decode(recoveryMessage('o', 'a', 'n'))).toBe('calimero.org-recovery.v1\0o\0a\0n');
    expect(await recoveryPublicKey(seed)).toBe('iojj3XQJ8ZX9UtstPLpdcspnCb8dlBIb83SIAbQPb1w');
    expect(await signRecovery(seed, 'o', 'a', 'n')).toBe(
      'bbbHMaH2SC50zQADskIDS5xg8WxZFrtxdasJzhzCOMZh-aBrUxeDKro2_UUIyU4PzH5LmsS1gQRQmVfx3E1eDw',
    );
  });

  it('refuses an empty or long nonce', async () => {
    await expect(signRecovery(seed, 'o', 'a', '')).rejects.toThrow();
    await expect(signRecovery(seed, 'o', 'a', 'n'.repeat(65))).rejects.toThrow();
  });

  it('reads a seed back from its written form', () => {
    const s = Uint8Array.from({ length: 32 }, (_, i) => (i * 7) & 0xff);
    const text = recoverySeedText(s);
    expect(text).toHaveLength(71);
    expect(parseRecoverySeed(text)).toEqual(s);
    expect(parseRecoverySeed(text.toUpperCase().replace(/-/g, ' '))).toEqual(s);
    expect(() => parseRecoverySeed(text.slice(0, 70))).toThrow();
    expect(() => parseRecoverySeed(text.replace(/0/g, 'g'))).toThrow();
  });

  it("derives core's hybrid key and signs v2 bytes core verifies", async () => {
    const seed = parseRecoverySeed(v2.seedText);
    const message = recoveryMessageV2(v2.org, v2.account, v2.nonce);
    expect(b64url(message)).toBe(v2.message);
    expect(await recoveryPublicKey(seed)).toBe(v2.ed25519PublicKey);
    const key = await recoveryHybridPublicKey(seed);
    expect(key).toBe(v2.publicKey);
    expect(fromB64url(key)).toHaveLength(1984);
    // Core's signature verifies here, and this one (hedged, so other bytes) verifies too.
    expect(await verifyHybrid(fromB64url(key), message, fromB64url(v2.signature))).toBe(true);
    const mine = await signRecoveryV2(seed, v2.org, v2.account, v2.nonce);
    expect(mine).toHaveLength(v2.signature.length);
    expect(await verifyHybrid(fromB64url(key), message, fromB64url(mine))).toBe(true);
    // A v1 message is not what v2 signs.
    expect(await verifyHybrid(fromB64url(key), recoveryMessage(v2.org, v2.account, v2.nonce), fromB64url(mine))).toBe(false);
    await expect(signRecoveryV2(seed, 'o', 'a', '')).rejects.toThrow();
  });
});
