import { describe, expect, it, vi } from 'vitest';

import { concat, fromHex, fromHexUnsized, hex } from '../crypto/internal.js';
import { SymmetricState, dh, initiate, x25519KeyPair, type X25519KeyPair } from './noise.js';
import {
  HANDSHAKE_COOKIE_HEADER,
  HANDSHAKE_PATH,
  RENEW_PATH,
  RESEND_OF_HEADER,
  SEALED_CONTENT_TYPE,
  SEALED_PATH,
  SealedTransportError,
  StaleTransportKeyError,
  createSealedFetch,
  openResponse,
  sealRequest,
  sessionFrom,
  transportKeyBinding,
  type RequestHead,
} from './sealed.js';

// Core's published vectors (`crates/server/src/sealed/tests.rs` and
// `crates/tee-attestation/src/generate.rs`), repeated verbatim: the node and
// this client are separate implementations of one wire format, and the node's
// half of the handshake is snow's.
const TRANSPORT_PUBLIC_VECTOR = '0faa684ed28867b97f4a6a2dee5df8ce974e76b7018e3f22a1c4cf2678570f20';
const HANDSHAKE_REQUEST_VECTOR =
  '020faa684ed28867b97f4a6a2dee5df8ce974e76b7018e3f22a1c4cf2678570f207b0d47d93427f831116078' +
  '1c7c733fd89f88970aef490d8aa0ee19a4cb8a1b1461fba335b4f3e9be8a34a61900e5b4be';
const HANDSHAKE_RESPONSE_VECTOR =
  '02ff2ee45601ec1b67310c7790404585ae697331eee1c1f8cf2419731c1fff3e6b7d6339b7296bdc4778248f' +
  '57126a10ee5b7fb39b0cb104dcbfcaaaf44d0e6017379638a4';
const SEALED_REQUEST_VECTOR =
  '025555555555555555555555555555555500000000000000019fa4301264a48bdf6811cfb1d7c3dad713ede5' +
  'ea1820608358ff2779cee1605efc3d97879f24d6cf302a7877beda552ca6714ef9d5496f978fdcdde522435c' +
  'f663e4be5f60170e8eab74161a913608fe268e5352fcd3090d62e2a12c92b06b51885d43c4d83dcfe544';
const SEALED_RESPONSE_VECTOR =
  '0000004f4873ec5a589a1e3585360440100bc00d20522fe35bac2221dcfe80341ce3069481d4794b801776f4' +
  'a76188b81887eb83cfccd2981229af48a3820df924261b3ff12d4b29340ca07c392ed4e0ee4bed0000001cfa' +
  '20a7633655179808da19e2fcbc81bc219262fc4f5406582834f549000000111426897864d7a92eec9261fe29' +
  '93415592';
const TRANSPORT_BINDING_VECTOR = '30274595433e8afc5d4035e30a2b599d93caf0d470867527f13dc6af92fa12a8';

const PROLOGUE = new TextEncoder().encode('calimero/sealed-http/v2');
const transportKey = fromHex(TRANSPORT_PUBLIC_VECTOR, 'transport', 32);
const vectorHead: RequestHead = {
  method: 'POST',
  path: '/jsonrpc',
  headers: [['content-type', 'application/json']],
};

/** The vector session: the handshake with core's fixed client ephemeral key. */
async function vectorSession() {
  const noise = await initiate(transportKey, PROLOGUE, new Uint8Array(32).fill(0x33));
  const session = await sessionFrom(noise, fromHexUnsized(HANDSHAKE_RESPONSE_VECTOR, 'response'));
  return { noise, session };
}

function streamOf(bytes: Uint8Array): Response {
  return new Response(bytes, { headers: { 'content-type': SEALED_CONTENT_TYPE } });
}

describe('sealed transport wire format', () => {
  it('opens the handshake exactly as the node expects', async () => {
    const { noise } = await vectorSession();
    expect(hex(concat(new Uint8Array([2]), transportKey, noise.message1))).toBe(HANDSHAKE_REQUEST_VECTOR);
  });

  it('seals a request under the session exactly as the node expects', async () => {
    const { session } = await vectorSession();
    const { envelope } = await sealRequest(session, vectorHead, new TextEncoder().encode('{}'));
    expect(hex(envelope)).toBe(SEALED_REQUEST_VECTOR);
  });

  it('opens the frames of a response the node sealed', async () => {
    const { session } = await vectorSession();
    const { header, requestId } = await sealRequest(session, vectorHead, new Uint8Array());
    const response = await openResponse(
      streamOf(fromHexUnsized(SEALED_RESPONSE_VECTOR, 'response')),
      session.responseKey,
      header,
      requestId,
    );
    expect(response.status).toBe(200);
    expect(response.headers.get('content-type')).toBe('application/json');
    expect(await response.text()).toBe('{"ok":true}');
  });

  it('refuses a handshake reply from anyone but the attested node', async () => {
    const noise = await initiate(transportKey, PROLOGUE, new Uint8Array(32).fill(0x33));
    const forged = fromHexUnsized(HANDSHAKE_RESPONSE_VECTOR, 'response');
    forged[forged.length - 1] ^= 1;
    await expect(sessionFrom(noise, forged)).rejects.toThrow(/did not come from the attested node/);
  });

  it('refuses a response frame that anyone but the node sealed', async () => {
    const { session } = await vectorSession();
    const { header, requestId } = await sealRequest(session, vectorHead, new Uint8Array());
    const forged = fromHexUnsized(SEALED_RESPONSE_VECTOR, 'response');
    forged[forged.length - 1] ^= 1;
    const response = await openResponse(streamOf(forged), session.responseKey, header, requestId);
    await expect(response.text()).rejects.toThrow(/did not open/);
  });

  it('notices a response cut short before its end frame', async () => {
    const { session } = await vectorSession();
    const { header, requestId } = await sealRequest(session, vectorHead, new Uint8Array());
    const whole = fromHexUnsized(SEALED_RESPONSE_VECTOR, 'response');
    const endFrame = 4 + 1 + 16;
    const response = await openResponse(
      streamOf(whole.slice(0, whole.length - endFrame)),
      session.responseKey,
      header,
      requestId,
    );
    await expect(response.text()).rejects.toThrow(/cut short/);
  });

  it('refuses a frame larger than the node ever sends, before buffering it', async () => {
    const { session } = await vectorSession();
    const { header, requestId } = await sealRequest(session, vectorHead, new Uint8Array());
    let pulled = 0;
    const endless = new ReadableStream<Uint8Array>({
      pull(controller) {
        pulled += 1;
        controller.enqueue(pulled === 1 ? new Uint8Array([0xff, 0xff, 0xff, 0xff]) : new Uint8Array(1024));
      },
    });
    const response = new Response(endless, { headers: { 'content-type': SEALED_CONTENT_TYPE } });
    await expect(openResponse(response, session.responseKey, header, requestId)).rejects.toThrow(
      /larger than the node sends/,
    );
    expect(pulled).toBeLessThan(3);
  });

  it('computes the transport binding the node puts in its quote', async () => {
    const binding = await transportKeyBinding(new Uint8Array(32).fill(0x11), new Uint8Array(32).fill(0x22));
    expect(hex(binding)).toBe(TRANSPORT_BINDING_VECTOR);
  });
});

interface Answer {
  status: number;
  headers: Array<[string, string]>;
  /** Body pieces, each sent as its own frame, `delayMs` apart. */
  chunks: Array<string | Uint8Array>;
  delayMs?: number;
}

/**
 * A stand-in node: answers the Noise handshake with its transport secret and
 * seals its answers frame by frame, as core does.
 */
class StandInNode {
  static readonly baseUrl = 'https://tee-node.example/node';
  handshakes = 0;
  requests: Array<{ head: RequestHead; body: string }> = [];
  private sessions = new Map<string, { requestKey: CryptoKey; responseKey: CryptoKey }>();
  /** Every session's request key, forgotten or not, to check a resend's proof as the node does. */
  private requestKeys = new Map<string, CryptoKey>();
  /** Run the next request, then answer it with a forged `unknown_session`, as a relay can. */
  forgeUnknownSessionOnce = false;
  /** In-session renewals served; with `oldNode` set, /sealed/renew is an unknown route (404). */
  renewals = 0;
  oldNode = false;
  /** Answer /sealed/renew with 200 and a body that is no handshake reply. */
  garbageRenewal = false;
  /** Refuse in the envelope nodes released before the common error shape used. */
  legacyRefusals = false;

  private constructor(
    private transport: X25519KeyPair,
    private answer: (head: RequestHead, body: string) => Answer,
  ) {}

  static async start(answer: (head: RequestHead, body: string) => Answer): Promise<StandInNode> {
    return new StandInNode(await x25519KeyPair(), answer);
  }

  get transportKey(): Uint8Array {
    return this.transport.publicKey;
  }

  async restart(): Promise<void> {
    this.transport = await x25519KeyPair();
    this.sessions.clear();
  }

  forgetSessions(): void {
    this.sessions.clear();
  }

  fetch = vi.fn(async (url: string, init: RequestInit): Promise<Response> => {
    const body = init.body as Uint8Array;
    if (url === `${StandInNode.baseUrl}${HANDSHAKE_PATH}`) return this.handshake(body);
    if (url === `${StandInNode.baseUrl}${SEALED_PATH}`) return this.exchange(body);
    throw new Error(`unexpected ${url}`);
  });

  private async handshake(body: Uint8Array): Promise<Response> {
    if (hex(body.slice(1, 33)) !== hex(this.transport.publicKey)) {
      return refusal(409, 'stale_transport_key', this.legacyRefusals);
    }
    this.handshakes += 1;
    return new Response(await this.open(body), { headers: { 'content-type': SEALED_CONTENT_TYPE } });
  }

  /** Run the NK responder over a handshake request body and register the session: `0x02 || message 2`. */
  private async open(body: Uint8Array): Promise<Uint8Array> {
    const message1 = body.slice(33);
    const state = await SymmetricState.initialize();
    await state.mixHash(PROLOGUE);
    await state.mixHash(this.transport.publicKey);
    const remote = message1.slice(0, 32);
    await state.mixHash(remote);
    await state.mixKey(await dh(this.transport.privateKey, remote));
    await state.decryptAndHash(message1.slice(32));
    const ephemeral = await x25519KeyPair();
    await state.mixHash(ephemeral.publicKey);
    await state.mixKey(await dh(ephemeral.privateKey, remote));
    const sessionId = crypto.getRandomValues(new Uint8Array(16));
    const payload = concat(sessionId, new Uint8Array([0, 0, 0x0e, 0x10]));
    const message2 = concat(ephemeral.publicKey, await state.encryptAndHash(payload));
    const [requestKey, responseKey] = await state.split();
    this.requestKeys.set(hex(sessionId), await crypto.subtle.importKey('raw', requestKey, 'AES-GCM', false, ['decrypt']));
    this.sessions.set(hex(sessionId), {
      requestKey: await crypto.subtle.importKey('raw', requestKey, 'AES-GCM', false, ['decrypt']),
      responseKey: await crypto.subtle.importKey('raw', responseKey, 'AES-GCM', false, ['encrypt']),
    });
    return concat(new Uint8Array([2]), message2);
  }

  private async exchange(envelope: Uint8Array): Promise<Response> {
    const header = envelope.slice(0, 25);
    const keys = this.sessions.get(hex(header.slice(1, 17)));
    if (!keys) return refusal(409, 'unknown_session');
    const requestId = header.slice(17, 25);
    const iv = (index: number) => concat(requestId, new Uint8Array([0, 0, 0, index]));
    const inner = new Uint8Array(
      await crypto.subtle.decrypt(
        { name: 'AES-GCM', iv: iv(0), additionalData: header },
        keys.requestKey,
        envelope.slice(25),
      ),
    );
    const len = new DataView(inner.buffer).getUint32(0, false);
    const head = JSON.parse(new TextDecoder().decode(inner.slice(4, 4 + len))) as RequestHead;
    const body = new TextDecoder().decode(inner.slice(4 + len));
    this.requests.push({ head, body });
    let reply: Answer;
    if (head.path === '/sealed/renew' && !this.oldNode) {
      this.renewals += 1;
      reply = { status: 200, headers: [], chunks: [this.garbageRenewal ? 'garbage' : await this.open(inner.slice(4 + len))] };
    } else {
      reply = this.answer(head, body);
    }
    if (this.forgeUnknownSessionOnce) {
      this.forgeUnknownSessionOnce = false;
      return refusal(409, 'unknown_session');
    }

    let index = 0;
    const frame = async (kind: number, data: Uint8Array) => {
      const sealed = new Uint8Array(
        await crypto.subtle.encrypt(
          { name: 'AES-GCM', iv: iv(index++), additionalData: header },
          keys.responseKey,
          concat(new Uint8Array([kind]), data),
        ),
      );
      const length = new Uint8Array(4);
      new DataView(length.buffer).setUint32(0, sealed.length, false);
      return concat(length, sealed);
    };
    const encode = (text: string) => new TextEncoder().encode(text);
    const stream = new ReadableStream<Uint8Array>({
      async start(controller) {
        controller.enqueue(await frame(0, encode(JSON.stringify({ status: reply.status, headers: reply.headers }))));
        for (const chunk of reply.chunks) {
          if (reply.delayMs) await new Promise((resolve) => setTimeout(resolve, reply.delayMs));
          controller.enqueue(await frame(1, typeof chunk === 'string' ? encode(chunk) : chunk));
        }
        controller.enqueue(await frame(2, new Uint8Array()));
        controller.close();
      },
    });
    return new Response(stream, { headers: { 'content-type': SEALED_CONTENT_TYPE } });
  }

  /**
   * Whether `value` is a resend proof the node accepts: the original session
   * id, request id and the AES-GCM tag of nothing under that session's request
   * key, as core's `server::resend_proof_holds` checks it.
   */
  async resendProofHolds(value: string): Promise<boolean> {
    const [sessionId, requestId, tag] = value.split('.');
    const key = this.requestKeys.get(sessionId);
    if (!key || !/^\d+$/.test(requestId) || !tag) return false;
    const iv = new Uint8Array(12);
    new DataView(iv.buffer).setBigUint64(0, BigInt(requestId), false);
    new DataView(iv.buffer).setUint32(8, 0xffffffff, false);
    const aad = concat(new TextEncoder().encode('calimero.sealed.resend.v1\0'), fromHexUnsized(sessionId, 'session'));
    try {
      await crypto.subtle.decrypt({ name: 'AES-GCM', iv, additionalData: aad }, key, fromHexUnsized(tag, 'tag'));
      return true;
    } catch {
      return false;
    }
  }
}

/** A node's refusal: the common `{ status, error, message }`, or with `legacy` the `{ error: { code, message } }` nodes released before it answer. */
function refusal(status: number, code: string, legacy = false): Response {
  const body = legacy ? { error: { code, message: code } } : { status, error: code, message: code };
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json' },
  });
}

const ok = (body = '{}'): Answer => ({ status: 200, headers: [['content-type', 'application/json']], chunks: [body] });

describe('createSealedFetch', () => {
  const baseUrl = StandInNode.baseUrl;

  it('delivers the whole request to the node and returns its answer as a Response', async () => {
    const node = await StandInNode.start(() => ({
      status: 201,
      headers: [['x-answer', 'yes']],
      chunks: ['{"result":', '42}'],
    }));
    const sealedFetch = createSealedFetch({ baseUrl, transportPublicKey: node.transportKey, fetch: node.fetch as never });

    const response = await sealedFetch(`${baseUrl}/jsonrpc?x=1`, {
      method: 'POST',
      headers: { authorization: 'Bearer secret-token', 'content-type': 'application/json' },
      body: '{"method":"secret-call"}',
    });

    expect(node.requests[0].head.method).toBe('POST');
    expect(node.requests[0].head.path).toBe('/jsonrpc?x=1');
    expect(node.requests[0].head.headers).toContainEqual(['authorization', 'Bearer secret-token']);
    expect(node.requests[0].body).toBe('{"method":"secret-call"}');
    expect(response.status).toBe(201);
    expect(response.headers.get('x-answer')).toBe('yes');
    expect(await response.json()).toEqual({ result: 42 });

    const wire = node.fetch.mock.calls.map(([, init]) => new TextDecoder('latin1').decode(init.body as Uint8Array)).join('');
    expect(wire).not.toContain('secret-token');
    expect(wire).not.toContain('secret-call');
    expect(wire).not.toContain('jsonrpc');
  });

  it('opens one session for many requests, concurrent ones included', async () => {
    const node = await StandInNode.start(() => ok());
    const sealedFetch = createSealedFetch({ baseUrl, transportPublicKey: node.transportKey, fetch: node.fetch as never });
    await Promise.all([1, 2, 3].map(() => sealedFetch(`${baseUrl}/admin-api/health`)));
    await sealedFetch(`${baseUrl}/admin-api/health`);
    expect(node.handshakes).toBe(1);
    expect(node.requests).toHaveLength(4);
  });

  it('opens a new session when the node dropped the old one, and retries', async () => {
    const node = await StandInNode.start(() => ok('"again"'));
    const sealedFetch = createSealedFetch({ baseUrl, transportPublicKey: node.transportKey, fetch: node.fetch as never });
    await sealedFetch(`${baseUrl}/admin-api/health`);
    node.forgetSessions();
    const response = await sealedFetch(`${baseUrl}/admin-api/health`);
    expect(await response.json()).toBe('again');
    expect(node.handshakes).toBe(2);
  });

  it('marks a resend after unknown_session with the request it repeats, and a fresh request not', async () => {
    const node = await StandInNode.start(() => ok('"done"'));
    const sealedFetch = createSealedFetch({ baseUrl, transportPublicKey: node.transportKey, fetch: node.fetch as never });
    const resendOf = (index: number) =>
      node.requests[index].head.headers.find(([name]) => name === RESEND_OF_HEADER)?.[1];

    await sealedFetch(`${baseUrl}/admin-api/invites`, { method: 'POST', body: '{"n":1}' });
    node.forgeUnknownSessionOnce = true;
    const response = await sealedFetch(`${baseUrl}/admin-api/invites`, { method: 'POST', body: '{"n":2}' });

    expect(await response.json()).toBe('done');
    expect(node.requests.map((r) => r.body)).toEqual(['{"n":1}', '{"n":2}', '{"n":2}']);
    expect(resendOf(0)).toBeUndefined();
    expect(resendOf(1)).toBeUndefined();
    const proof = resendOf(2);
    expect(proof).toMatch(/^[0-9a-f]{32}\.2\.[0-9a-f]{32}$/);
    expect(await node.resendProofHolds(proof as string)).toBe(true);
    expect(node.handshakes).toBe(2);

    await sealedFetch(`${baseUrl}/admin-api/invites`, { method: 'POST', body: '{"n":3}' });
    expect(resendOf(3)).toBeUndefined();
  });

  it('does not send a request again once its session may have lapsed', async () => {
    const node = await StandInNode.start(() => ok());
    const sealedFetch = createSealedFetch({ baseUrl, transportPublicKey: node.transportKey, fetch: node.fetch as never });
    const start = Date.now();
    const clock = vi.spyOn(Date, 'now').mockReturnValue(start);
    try {
      await sealedFetch(`${baseUrl}/admin-api/health`);
      // The node answers past the session's hour: it keeps nothing of it then,
      // so a resend could not be told apart from the original.
      const real = node.fetch.getMockImplementation() as typeof node.fetch;
      node.fetch.mockImplementationOnce(async (url: string, init: RequestInit) => {
        clock.mockReturnValue(start + 3600_000 + 1);
        return real(url, init);
      });
      node.forgeUnknownSessionOnce = true;
      await expect(
        sealedFetch(`${baseUrl}/admin-api/invites`, { method: 'POST', body: '{}' }),
      ).rejects.toThrow(/lapsed with a request in it/);
      expect(node.requests).toHaveLength(2);
      expect(node.handshakes).toBe(1);
    } finally {
      clock.mockRestore();
    }
  });

  it('renews inside the session, sealed, without a second anonymous handshake', async () => {
    const node = await StandInNode.start(() => ok('"fine"'));
    const sealedFetch = createSealedFetch({ baseUrl, transportPublicKey: node.transportKey, fetch: node.fetch as never });
    const start = Date.now();
    const clock = vi.spyOn(Date, 'now').mockReturnValue(start);
    try {
      await sealedFetch(`${baseUrl}/admin-api/health`);
      clock.mockReturnValue(start + 3600_000 - 30_000);
      const response = await sealedFetch(`${baseUrl}/admin-api/health`);
      expect(await response.json()).toBe('fine');
      await sealedFetch(`${baseUrl}/admin-api/health`);
    } finally {
      clock.mockRestore();
    }
    expect(node.handshakes).toBe(1);
    expect(node.renewals).toBe(1);
    const renewal = node.requests.find((r) => r.head.path === '/sealed/renew');
    expect(renewal?.head).toEqual({ method: 'POST', path: '/sealed/renew', headers: [] });
    expect(node.fetch.mock.calls.map(([url]) => url)).not.toContain(`${baseUrl}${RENEW_PATH}`);
    expect(node.requests.filter((r) => r.head.path !== '/sealed/renew')).toHaveLength(3);
  });

  it('falls back to the anonymous handshake when the node does not renew in the session', async () => {
    const node = await StandInNode.start((head) =>
      head.path === '/sealed/renew' ? { status: 404, headers: [], chunks: ['{}'] } : ok('"fine"'),
    );
    node.oldNode = true;
    const sealedFetch = createSealedFetch({ baseUrl, transportPublicKey: node.transportKey, fetch: node.fetch as never });
    const start = Date.now();
    const clock = vi.spyOn(Date, 'now').mockReturnValue(start);
    try {
      await sealedFetch(`${baseUrl}/admin-api/health`);
      clock.mockReturnValue(start + 3600_000 - 30_000);
      const response = await sealedFetch(`${baseUrl}/admin-api/health`);
      expect(await response.json()).toBe('fine');
    } finally {
      clock.mockRestore();
    }
    expect(node.renewals).toBe(0);
    expect(node.handshakes).toBe(2);
  });

  it('falls back to the anonymous handshake when the renewal reply is not a handshake reply', async () => {
    const node = await StandInNode.start(() => ok('"fine"'));
    node.garbageRenewal = true;
    const sealedFetch = createSealedFetch({ baseUrl, transportPublicKey: node.transportKey, fetch: node.fetch as never });
    const start = Date.now();
    const clock = vi.spyOn(Date, 'now').mockReturnValue(start);
    try {
      await sealedFetch(`${baseUrl}/admin-api/health`);
      clock.mockReturnValue(start + 3600_000 - 30_000);
      const response = await sealedFetch(`${baseUrl}/admin-api/health`);
      expect(await response.json()).toBe('fine');
    } finally {
      clock.mockRestore();
    }
    expect(node.renewals).toBe(1);
    expect(node.handshakes).toBe(2);
  });

  it('goes straight to the anonymous handshake when the session is already expired', async () => {
    const node = await StandInNode.start(() => ok());
    const sealedFetch = createSealedFetch({ baseUrl, transportPublicKey: node.transportKey, fetch: node.fetch as never });
    const start = Date.now();
    const clock = vi.spyOn(Date, 'now').mockReturnValue(start);
    try {
      await sealedFetch(`${baseUrl}/admin-api/health`);
      clock.mockReturnValue(start + 3600_000 + 1);
      await sealedFetch(`${baseUrl}/admin-api/health`);
    } finally {
      clock.mockRestore();
    }
    expect(node.renewals).toBe(0);
    expect(node.handshakes).toBe(2);
  });

  it('attests again, through the caller, when the node restarted', async () => {
    const node = await StandInNode.start(() => ok());
    const attest = vi.fn(async () => node.transportKey);
    const sealedFetch = createSealedFetch({ baseUrl, transportPublicKey: attest, fetch: node.fetch as never });
    await sealedFetch(`${baseUrl}/admin-api/health`);
    await node.restart();
    const response = await sealedFetch(`${baseUrl}/admin-api/health`);
    expect(response.status).toBe(200);
    expect(attest).toHaveBeenCalledTimes(2);
  });

  it('tells the caller to attest again when given a fixed key and the node restarted', async () => {
    const node = await StandInNode.start(() => ok());
    const sealedFetch = createSealedFetch({ baseUrl, transportPublicKey: node.transportKey, fetch: node.fetch as never });
    await node.restart();
    await expect(sealedFetch(`${baseUrl}/admin-api/health`)).rejects.toBeInstanceOf(StaleTransportKeyError);
  });

  it('refuses a handshake reply too long to be one', async () => {
    const carrier = vi.fn().mockResolvedValue(
      new Response(new Uint8Array(4096), { headers: { 'content-type': SEALED_CONTENT_TYPE } }),
    );
    const sealedFetch = createSealedFetch({ baseUrl, transportPublicKey: transportKey, fetch: carrier });
    await expect(sealedFetch(`${baseUrl}/admin-api/health`)).rejects.toThrow(/too long/);
  });

  it('waits and retries once when the node is too busy to open a session', async () => {
    const node = await StandInNode.start(() => ok());
    let refused = 0;
    const carrier = vi.fn(async (url: string, init: RequestInit) => {
      if (url.endsWith(HANDSHAKE_PATH) && refused === 0) {
        refused += 1;
        const busy = refusal(503, 'busy');
        busy.headers.set('retry-after', '0.01');
        return busy;
      }
      return node.fetch(url, init);
    });
    const sealedFetch = createSealedFetch({ baseUrl, transportPublicKey: node.transportKey, fetch: carrier as never });
    const response = await sealedFetch(`${baseUrl}/admin-api/health`);
    expect(response.status).toBe(200);
    expect(node.handshakes).toBe(1);
  });

  describe('handshake cookie', () => {
    const VALID_COOKIE = `1.${'0'.repeat(64)}`;
    const cookieRefusal = (cookie?: string) => {
      const busy = refusal(503, 'busy');
      busy.headers.set('retry-after', '0.01');
      if (cookie) busy.headers.set(HANDSHAKE_COOKIE_HEADER, cookie);
      return busy;
    };
    const handshakeCalls = (carrier: ReturnType<typeof vi.fn>) =>
      carrier.mock.calls.filter(([url]) => (url as string).endsWith(HANDSHAKE_PATH)) as Array<[string, RequestInit]>;
    const headerOf = (init: RequestInit) => new Headers(init.headers).get(HANDSHAKE_COOKIE_HEADER);

    it('resends the same handshake with the cookie the node sent', async () => {
      const node = await StandInNode.start(() => ok());
      const carrier = vi.fn(async (url: string, init: RequestInit) => {
        if (url.endsWith(HANDSHAKE_PATH) && node.handshakes === 0 && !headerOf(init)) return cookieRefusal(VALID_COOKIE);
        return node.fetch(url, init);
      });
      const sealedFetch = createSealedFetch({ baseUrl, transportPublicKey: node.transportKey, fetch: carrier as never });
      expect((await sealedFetch(`${baseUrl}/admin-api/health`)).status).toBe(200);
      const [first, second] = handshakeCalls(carrier);
      expect(handshakeCalls(carrier)).toHaveLength(2);
      expect(headerOf(first[1])).toBeNull();
      expect(headerOf(second[1])).toBe(VALID_COOKIE);
      expect(hex(second[1].body as Uint8Array)).toBe(hex(first[1].body as Uint8Array));
      expect(node.handshakes).toBe(1);
    });

    it('falls to the busy retry when the node refuses the cookie resend', async () => {
      const node = await StandInNode.start(() => ok());
      let refused = 0;
      const carrier = vi.fn(async (url: string, init: RequestInit) => {
        if (url.endsWith(HANDSHAKE_PATH) && refused < 2) {
          refused += 1;
          return cookieRefusal(refused === 1 ? VALID_COOKIE : `2.${'1'.repeat(64)}`);
        }
        return node.fetch(url, init);
      });
      const sealedFetch = createSealedFetch({ baseUrl, transportPublicKey: node.transportKey, fetch: carrier as never });
      expect((await sealedFetch(`${baseUrl}/admin-api/health`)).status).toBe(200);
      const calls = handshakeCalls(carrier);
      expect(calls.map(([, init]) => headerOf(init))).toEqual([null, VALID_COOKIE, null]);
      expect(node.handshakes).toBe(1);
    });

    it.each([
      ['malformed', 'opaque-cookie'],
      ['over-long', `${'1'.repeat(21)}.${'a'.repeat(64)}`],
    ])('never echoes a %s cookie', async (_name, bad) => {
      const node = await StandInNode.start(() => ok());
      let refused = false;
      const carrier = vi.fn(async (url: string, init: RequestInit) => {
        if (url.endsWith(HANDSHAKE_PATH) && !refused) {
          refused = true;
          return cookieRefusal(bad);
        }
        return node.fetch(url, init);
      });
      const sealedFetch = createSealedFetch({ baseUrl, transportPublicKey: node.transportKey, fetch: carrier as never });
      expect((await sealedFetch(`${baseUrl}/admin-api/health`)).status).toBe(200);
      expect(handshakeCalls(carrier).map(([, init]) => headerOf(init))).toEqual([null, null]);
    });

    it('sends no cookie header when the node sent none', async () => {
      const node = await StandInNode.start(() => ok());
      const carrier = vi.fn(async (url: string, init: RequestInit) => {
        if (url.endsWith(HANDSHAKE_PATH) && node.handshakes === 0 && !refusedOnce.done) {
          refusedOnce.done = true;
          return cookieRefusal();
        }
        return node.fetch(url, init);
      });
      const refusedOnce = { done: false };
      const sealedFetch = createSealedFetch({ baseUrl, transportPublicKey: node.transportKey, fetch: carrier as never });
      expect((await sealedFetch(`${baseUrl}/admin-api/health`)).status).toBe(200);
      expect(handshakeCalls(carrier).map(([, init]) => headerOf(init))).toEqual([null, null]);
    });
  });

  it('opens the session at /sealed/handshake and sends requests to /sealed', async () => {
    const node = await StandInNode.start(() => ok());
    const sealedFetch = createSealedFetch({ baseUrl, transportPublicKey: node.transportKey, fetch: node.fetch as never });
    expect((await sealedFetch(`${baseUrl}/admin-api/health`)).status).toBe(200);
    const urls = node.fetch.mock.calls.map(([url]) => url);
    expect(HANDSHAKE_PATH).toBe('/sealed/handshake');
    expect(SEALED_PATH).toBe('/sealed');
    expect(urls).toEqual([`${baseUrl}/sealed/handshake`, `${baseUrl}/sealed`]);
  });

  it.each([
    [404, 'not_found'],
    [405, 'method_not_allowed'],
    [403, 'sealed_required'],
  ])('reports a %i at /sealed/handshake without trying another path', async (status, code) => {
    // A node from before 1.0.0-rc.25 serves no /sealed/handshake; it is not supported.
    const carrier = vi.fn(async () => refusal(status, code));
    const sealedFetch = createSealedFetch({ baseUrl, transportPublicKey: transportKey, fetch: carrier });
    const error = await sealedFetch(`${baseUrl}/admin-api/health`).catch((e: unknown) => e);
    expect(error).toBeInstanceOf(SealedTransportError);
    expect((error as SealedTransportError).status).toBe(status);
    expect(carrier).toHaveBeenCalledTimes(1);
    expect(carrier).toHaveBeenCalledWith(`${baseUrl}${HANDSHAKE_PATH}`, expect.anything());
  });

  it('reports a plain 404 at /sealed/handshake without trying another path', async () => {
    const carrier = vi.fn(async () => new Response('Not Found', { status: 404 }));
    const sealedFetch = createSealedFetch({ baseUrl, transportPublicKey: transportKey, fetch: carrier });
    const error = await sealedFetch(`${baseUrl}/admin-api/health`).catch((e: unknown) => e);
    expect(error).toBeInstanceOf(SealedTransportError);
    expect((error as SealedTransportError).status).toBe(404);
    expect(carrier).toHaveBeenCalledTimes(1);
  });

  it.each([
    ['the common', false],
    ['an older node\'s', true],
  ])('attests again when a restarted node refuses in %s envelope', async (_, legacy) => {
    const node = await StandInNode.start(() => ok());
    node.legacyRefusals = legacy;
    const attest = vi.fn(async () => node.transportKey);
    const sealedFetch = createSealedFetch({ baseUrl, transportPublicKey: attest, fetch: node.fetch as never });
    await sealedFetch(`${baseUrl}/admin-api/health`);
    await node.restart();
    expect((await sealedFetch(`${baseUrl}/admin-api/health`)).status).toBe(200);
    expect(attest).toHaveBeenCalledTimes(2);
  });

  it.each([
    ['the common', false],
    ['an older node\'s', true],
  ])('reads a refusal in %s envelope as the same SealedTransportError', async (_, legacy) => {
    const carrier = vi.fn(async () => refusal(400, 'malformed', legacy));
    const sealedFetch = createSealedFetch({ baseUrl, transportPublicKey: transportKey, fetch: carrier });
    const error = await sealedFetch(`${baseUrl}/admin-api/health`).catch((e: unknown) => e);
    expect(error).toBeInstanceOf(SealedTransportError);
    expect((error as SealedTransportError).code).toBe('malformed');
    expect((error as SealedTransportError).message).toBe('Sealed request refused: malformed');
  });

  it('passes a node refusal on as a SealedTransportError', async () => {
    const carrier = vi.fn().mockResolvedValue(refusal(400, 'malformed'));
    const sealedFetch = createSealedFetch({ baseUrl, transportPublicKey: transportKey, fetch: carrier });
    const error = await sealedFetch(`${baseUrl}/admin-api/health`).catch((e: unknown) => e);
    expect(error).toBeInstanceOf(SealedTransportError);
    expect((error as SealedTransportError).code).toBe('malformed');
  });

  it('hands over a streamed body frame by frame, before the stream ends', async () => {
    const node = await StandInNode.start(() => ({
      status: 200,
      headers: [['content-type', 'text/event-stream']],
      chunks: ['data: one\n\n', 'data: two\n\n'],
      delayMs: 50,
    }));
    const sealedFetch = createSealedFetch({ baseUrl, transportPublicKey: node.transportKey, fetch: node.fetch as never });
    const response = await sealedFetch(`${baseUrl}/sse`, { headers: { accept: 'text/event-stream' } });
    expect(response.headers.get('content-type')).toBe('text/event-stream');
    const reader = response.body!.getReader();
    const first = await reader.read();
    expect(new TextDecoder().decode(first.value)).toBe('data: one\n\n');
    const second = await reader.read();
    expect(new TextDecoder().decode(second.value)).toBe('data: two\n\n');
    expect((await reader.read()).done).toBe(true);
  });

  it('never sends a request outside the node in the clear', async () => {
    const carrier = vi.fn();
    const sealedFetch = createSealedFetch({ baseUrl, transportPublicKey: transportKey, fetch: carrier });
    await expect(sealedFetch('https://elsewhere.example/node/jsonrpc')).rejects.toThrow(/Refusing/);
    await expect(sealedFetch('https://tee-node.example/other/jsonrpc')).rejects.toThrow(/Refusing/);
    expect(carrier).not.toHaveBeenCalled();
  });
});
