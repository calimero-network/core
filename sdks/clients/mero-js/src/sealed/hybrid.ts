/**
 * The post-quantum half of a hybrid sealed handshake (version {@link HYBRID_VERSION}),
 * as core's `crates/sealed/src/hybrid.rs` runs it on the node.
 *
 * The classic handshake agrees its keys with X25519 alone, so whoever records it
 * today opens the session once a quantum computer can solve X25519. The hybrid
 * handshake runs the same Noise NK under its own prologue and carries an
 * ML-KEM-1024 exchange (FIPS 203) in its payloads:
 *
 * ```text
 * message 1 payload   the client's ephemeral ML-KEM-1024 encapsulation key (1568 bytes)
 * message 2 payload   session_id(16) || lifetime secs (u32 BE) || ML-KEM-1024 ciphertext (1568 bytes)
 * session keys        HKDF-SHA256(salt = Noise handshake hash,
 *                                 ikm  = Noise request key || Noise response key || ML-KEM secret,
 *                                 info = MIX_LABEL || " request" / " response")
 * ```
 *
 * The keys stay secret while either X25519 or ML-KEM holds.
 *
 * Spec: [Encryption in transit](https://calimero-network.github.io/core/protocol/encryption/#in-transit).
 */

import { ml_kem1024 } from '@noble/post-quantum/ml-kem.js';

import { concat } from '../crypto/internal.js';

/** The handshake version byte of a hybrid session (Noise NK + ML-KEM-1024). */
export const HYBRID_VERSION = 4;
/** The prologue of a hybrid handshake: a classic transcript never yields hybrid keys. */
export const HYBRID_PROLOGUE = new TextEncoder().encode('calimero/sealed-http/v2+mlkem1024');
/** An ML-KEM-1024 encapsulation key. */
export const ENCAPSULATION_KEY_LEN = 1568;
/** An ML-KEM-1024 ciphertext. */
export const CIPHERTEXT_LEN = 1568;
const MIX_LABEL = 'calimero/sealed-http/hybrid-mlkem1024/v1';

/**
 * The response header a node with the hybrid handshake puts in the head of
 * every sealed response: a comma-separated list of its post-quantum
 * capabilities, sealed under the session keys, so nobody on the path adds or
 * strips it; core's `hybrid::CAPABILITIES_HEADER`
 * ([Downgrade protection](https://calimero-network.github.io/core/protocol/networking/#downgrade-protection)).
 */
export const CAPABILITIES_HEADER = 'x-calimero-pq';
/** The {@link CAPABILITIES_HEADER} token of a node that answers the hybrid handshake. */
export const HANDSHAKE_CAPABILITY = 'handshake';

/**
 * Whether a session's keys also come from an ML-KEM-1024 exchange, so a
 * handshake recorded now stays closed to a quantum computer later; core's
 * `PostQuantum`.
 *
 * - `'off'`: X25519 alone (handshake version 2).
 * - `'prefer'` (the default): hybrid, and classic with a node that refuses it
 *   (a release before the hybrid handshake answers `malformed`), asked again
 *   whenever the node's transport key changes. The refusal comes in the clear,
 *   so before the classic session carries anything of the caller's the client
 *   asks the node inside it whether it has the hybrid handshake
 *   ({@link CAPABILITIES_HEADER}); a node that says so had its refusal forged,
 *   and the request fails with `DowngradeDetectedError`.
 * - `'require'`: hybrid only; a node that refuses it is not talked to.
 */
export type PostQuantum = 'off' | 'prefer' | 'require';

/** The client's ephemeral ML-KEM-1024 key pair, held for one handshake. */
export interface KemInitiator {
  /** The encapsulation key, message 1's payload. */
  encapsulationKey: Uint8Array;
  /** The shared secret in `ciphertext`, message 2's trailing payload. */
  decapsulate(ciphertext: Uint8Array): Uint8Array;
}

export function kemInitiator(): KemInitiator {
  const { publicKey, secretKey } = ml_kem1024.keygen();
  return {
    encapsulationKey: publicKey,
    decapsulate(ciphertext) {
      if (ciphertext.length !== CIPHERTEXT_LEN) throw new Error('the ML-KEM exchange failed');
      try {
        return ml_kem1024.decapsulate(ciphertext, secretKey);
      } finally {
        secretKey.fill(0);
      }
    },
  };
}

/**
 * The session's two keys from Noise's split and the ML-KEM secret, bound to
 * the handshake hash; the node derives the same.
 */
export async function mix(
  handshakeHash: Uint8Array,
  request: Uint8Array,
  response: Uint8Array,
  kemSecret: Uint8Array,
): Promise<[Uint8Array, Uint8Array]> {
  const ikm = concat(request, response, kemSecret);
  const key = await crypto.subtle.importKey('raw', ikm, 'HKDF', false, ['deriveBits']);
  ikm.fill(0);
  const expand = async (direction: string) =>
    new Uint8Array(
      await crypto.subtle.deriveBits(
        {
          name: 'HKDF',
          hash: 'SHA-256',
          salt: handshakeHash,
          info: new TextEncoder().encode(`${MIX_LABEL}${direction}`),
        },
        key,
        256,
      ),
    );
  return [await expand(' request'), await expand(' response')];
}
