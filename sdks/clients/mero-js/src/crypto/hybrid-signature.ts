/**
 * Checking core's hybrid signature `ed25519+ml-dsa-65` (core's
 * `calimero_identity::hybrid`): a public key is the Ed25519 key (32 bytes) then the
 * ML-DSA-65 key (1952), a signature the Ed25519 signature (64) then the ML-DSA-65
 * one (3309), both over the same message, and both must verify.
 *
 * Spec: [Hybrid signature](https://github.com/calimero-network/core/blob/master/docs/design/post-quantum.md#hybrid-signature-ed25519ml-dsa-65).
 * The vector both sides check is core's `crates/identity/tests/fixtures/hybrid-signature-v1.json`.
 */

import { ml_dsa65 } from '@noble/post-quantum/ml-dsa.js';

import { buf } from '../client/recovery-key.js';

/** A hybrid public key's length: Ed25519's 32 bytes, then ML-DSA-65's 1952. */
export const HYBRID_PUBLIC_KEY_BYTES = 32 + 1952;
/** A hybrid signature's length: Ed25519's 64 bytes, then ML-DSA-65's 3309. */
export const HYBRID_SIGNATURE_BYTES = 64 + 3309;
/** The scheme's name, as a hybrid receipt or signed manifest names it. */
export const HYBRID_SCHEME = 'ed25519+ml-dsa-65';

/** Whether `signature` is both halves of `publicKey`'s signature over `message`. */
export async function verifyHybrid(publicKey: Uint8Array, message: Uint8Array, signature: Uint8Array): Promise<boolean> {
  if (publicKey.length !== HYBRID_PUBLIC_KEY_BYTES || signature.length !== HYBRID_SIGNATURE_BYTES) return false;
  const ed = await crypto.subtle.importKey('raw', buf(publicKey.subarray(0, 32)), { name: 'Ed25519' }, false, ['verify']);
  if (!(await crypto.subtle.verify('Ed25519', ed, buf(signature.subarray(0, 64)), buf(message)))) return false;
  try {
    return ml_dsa65.verify(signature.subarray(64), message, publicKey.subarray(32));
  } catch {
    return false;
  }
}
