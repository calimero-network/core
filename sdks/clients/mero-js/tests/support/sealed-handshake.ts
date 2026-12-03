/**
 * The node's half of the sealed handshake, classic (version 2) and hybrid
 * (version 4), as core's `crates/sealed/src/server.rs` answers it, for the
 * stand-in nodes. Synthetic keys only.
 */

import { ml_kem1024 } from '@noble/post-quantum/ml-kem.js';

import { concat, hex } from '../../src/crypto/internal.js';
import { ENCAPSULATION_KEY_LEN, HYBRID_PROLOGUE, HYBRID_VERSION, mix } from '../../src/sealed/hybrid.js';
import { SymmetricState, dh, x25519KeyPair, type X25519KeyPair } from '../../src/sealed/noise.js';

const VERSION = 2;
const PROLOGUE = new TextEncoder().encode('calimero/sealed-http/v2');
/** `version || transport_pk || Noise message 1` of a classic NK handshake. */
const HANDSHAKE_LEN = 1 + 32 + 32 + 16;
/**
 * The most of a handshake a node of a release before the hybrid one reads (an
 * identified, Noise IK, handshake's length) before it answers `400 malformed`
 * with the rest unread.
 */
export const OLD_NODE_HANDSHAKE_READ = 1 + 32 + 32 + 32 + 16 + 16;

export type HandshakeAnswer =
  | { refused: { status: number; code: string } }
  | { reply: Uint8Array; sessionId: Uint8Array; requestKey: Uint8Array; responseKey: Uint8Array; hybrid: boolean };

/**
 * Answer handshake `body` with `transport`'s key. `classicOnly` answers as a
 * release before the hybrid handshake: a body longer than
 * {@link OLD_NODE_HANDSHAKE_READ} is `malformed`, and only version 2 opens.
 */
export async function answerHandshake(
  transport: X25519KeyPair,
  body: Uint8Array,
  classicOnly = false,
): Promise<HandshakeAnswer> {
  const malformed = { refused: { status: 400, code: 'malformed' } };
  if (classicOnly && body.length > OLD_NODE_HANDSHAKE_READ) return malformed;
  const version = body[0];
  const hybrid = version === HYBRID_VERSION && !classicOnly;
  if (version !== VERSION && !hybrid) return { refused: { status: 400, code: 'unsupported_version' } };
  if (body.length !== HANDSHAKE_LEN + (hybrid ? ENCAPSULATION_KEY_LEN : 0)) return malformed;
  if (hex(body.slice(1, 33)) !== hex(transport.publicKey)) {
    return { refused: { status: 409, code: 'stale_transport_key' } };
  }
  const message1 = body.slice(33);
  const state = await SymmetricState.initialize();
  await state.mixHash(hybrid ? HYBRID_PROLOGUE : PROLOGUE);
  await state.mixHash(transport.publicKey);
  const remote = message1.slice(0, 32);
  await state.mixHash(remote);
  await state.mixKey(await dh(transport.privateKey, remote));
  const encapsulationKey = await state.decryptAndHash(message1.slice(32));
  const ephemeral = await x25519KeyPair();
  await state.mixHash(ephemeral.publicKey);
  await state.mixKey(await dh(ephemeral.privateKey, remote));
  const sessionId = crypto.getRandomValues(new Uint8Array(16));
  const lifetime = new Uint8Array([0, 0, 0x0e, 0x10]);
  let kemSecret: Uint8Array | undefined;
  let payload = concat(sessionId, lifetime);
  if (hybrid) {
    let encapsulated: { cipherText: Uint8Array; sharedSecret: Uint8Array };
    try {
      encapsulated = ml_kem1024.encapsulate(encapsulationKey);
    } catch {
      return malformed;
    }
    kemSecret = encapsulated.sharedSecret;
    payload = concat(payload, encapsulated.cipherText);
  }
  const message2 = concat(ephemeral.publicKey, await state.encryptAndHash(payload));
  let [requestKey, responseKey] = await state.split();
  if (kemSecret) [requestKey, responseKey] = await mix(state.handshakeHash(), requestKey, responseKey, kemSecret);
  return {
    reply: concat(new Uint8Array([hybrid ? HYBRID_VERSION : VERSION]), message2),
    sessionId,
    requestKey,
    responseKey,
    hybrid,
  };
}
