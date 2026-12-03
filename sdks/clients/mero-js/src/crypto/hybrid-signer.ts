/**
 * Making core's hybrid signature `ed25519+ml-dsa-65` from a 32-byte secret `S`
 * (core's `calimero_identity::hybrid::HybridKeyPair`): `S` is the Ed25519 seed,
 * and `HKDF-SHA256(salt = "calimero.hybrid-signature.v1", ikm = S, info = "ml-dsa-65", L = 32)`
 * is the ML-DSA-65 seed. A publisher key and an organization's recovery seed both
 * sign this way; {@link verifyHybrid} checks it.
 *
 * Spec: [Hybrid signature](https://github.com/calimero-network/core/blob/master/docs/design/post-quantum.md#hybrid-signature-ed25519ml-dsa-65).
 * The vector is core's `crates/identity/tests/fixtures/hybrid-signature-v1.json`.
 */

import { hkdf } from '@noble/hashes/hkdf.js';
import { sha256 } from '@noble/hashes/sha2.js';
import { ml_dsa65 } from '@noble/post-quantum/ml-dsa.js';

import { buf, privateKey, recoveryPublicKey } from '../client/recovery-key.js';
import { fromB64url } from '../runtime/passkey.js';

import { HYBRID_PUBLIC_KEY_BYTES, HYBRID_SIGNATURE_BYTES } from './hybrid-signature.js';

export { HYBRID_PUBLIC_KEY_BYTES, HYBRID_SCHEME, HYBRID_SIGNATURE_BYTES, verifyHybrid } from './hybrid-signature.js';

const SEED_SALT = new TextEncoder().encode('calimero.hybrid-signature.v1');
const SEED_INFO = new TextEncoder().encode('ml-dsa-65');

/** The ML-DSA-65 seed (FIPS 204's ξ) the secret makes. */
export function mlDsaSeed(secret: Uint8Array): Uint8Array {
  if (secret.length !== 32) throw new Error('a hybrid secret is 32 bytes');
  return hkdf(sha256, secret, SEED_SALT, SEED_INFO, 32);
}

/** Both halves of the key a 32-byte secret makes. */
export interface HybridSigner {
  /** Ed25519's 32 bytes, then ML-DSA-65's 1952. */
  readonly publicKey: Uint8Array;
  /**
   * Both halves' signatures over `message`: Ed25519's 64 bytes, then ML-DSA-65's 3309,
   * FIPS 204's deterministic variant as core's `calimero-bundle` signs, so a release
   * packed again is the same bytes (a node refuses a version installed with other contents).
   */
  sign(message: Uint8Array): Promise<Uint8Array>;
}

/** The hybrid key of `secret`; WebCrypto signs the Ed25519 half, `@noble/post-quantum` the ML-DSA-65 half. */
export async function hybridSigner(secret: Uint8Array): Promise<HybridSigner> {
  const ml = ml_dsa65.keygen(mlDsaSeed(secret));
  const ed = await privateKey(Uint8Array.from(secret), false);
  const publicKey = new Uint8Array(HYBRID_PUBLIC_KEY_BYTES);
  publicKey.set(fromB64url(await recoveryPublicKey(Uint8Array.from(secret))));
  publicKey.set(ml.publicKey, 32);
  return {
    publicKey,
    async sign(message: Uint8Array): Promise<Uint8Array> {
      const out = new Uint8Array(HYBRID_SIGNATURE_BYTES);
      out.set(new Uint8Array(await crypto.subtle.sign('Ed25519', ed, buf(message))));
      out.set(ml_dsa65.sign(message, ml.secretKey, { extraEntropy: false }), 64);
      return out;
    },
  };
}
