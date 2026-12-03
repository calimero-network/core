import { describe, expect, it } from 'vitest';

import { hex } from '../crypto/internal.js';
import { mix } from './hybrid.js';

// Core's vector for the hybrid key mix (`crates/sealed/src/hybrid.rs`,
// `the_mix_is_the_pinned_vector`), repeated verbatim: the node mixes with
// ring's HKDF, this client with WebCrypto's.
const MIX_REQUEST_VECTOR = '7c14d29f9bf84a046547af8cc548ce8c4046d9a059aed765c83dd3e7c0540db7';
const MIX_RESPONSE_VECTOR = 'fb177fa278c970ae8acc06fad3322b5a5e5cdb0624d37e23863dcd264f326cc2';

describe('hybrid handshake', () => {
  it('mixes the session keys exactly as the node does', async () => {
    const hash = Uint8Array.from({ length: 32 }, (_, i) => i);
    const [request, response] = await mix(
      hash,
      new Uint8Array(32).fill(0x11),
      new Uint8Array(32).fill(0x22),
      new Uint8Array(32).fill(0x33),
    );
    expect(hex(request)).toBe(MIX_REQUEST_VECTOR);
    expect(hex(response)).toBe(MIX_RESPONSE_VECTOR);
  });
});
