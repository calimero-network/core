/**
 * viewStream and its reader against the vectors core's `calimero-client` builds
 * (fixtures/stream-vectors.json): the same answers are taken or refused here as there.
 */

import { afterAll, beforeAll, beforeEach, describe, expect, it } from 'vitest';

import { StandInNode } from '../../tests/support/stand-in-node.js';
import { concat, hex } from '../crypto/internal.js';
import { THROTTLE_TRIES } from '../runtime/transport.js';
import { StreamError, StreamReader } from '../sealed/stream.js';
import { CalimeroClient, CalimeroError } from './index.js';
import vectors from './fixtures/stream-vectors.json' with { type: 'json' };

interface Vector {
  name: string;
  wire: string;
  ok: boolean;
  bytes?: string;
  sha256?: string;
}

const VECTORS = vectors.vectors as Vector[];
const bytesOf = (h: string) => Uint8Array.from(h.match(/../g) ?? [], (b) => parseInt(b, 16));
const STREAM = 'application/vnd.calimero.stream';

const node = new StandInNode();
beforeAll(() => node.start());
afterAll(() => node.stop());
beforeEach(() => {
  node.requests.length = 0;
});

const client = () => new CalimeroClient({ baseUrl: node.url, policy: { allowMock: true }, retry: { retries: 0, baseDelayMs: 1, maxDelayMs: 2 } });

/** Every chunk `viewStream` yields and what it returned, or the error that ended it after the chunks. */
async function drain(stream: AsyncGenerator<Uint8Array, { size: number; sha256: string }>) {
  const chunks: Uint8Array[] = [];
  for (;;) {
    try {
      const next = await stream.next();
      if (next.done) return { chunks, view: next.value, error: undefined };
      chunks.push(next.value as Uint8Array);
    } catch (error) {
      return { chunks, view: undefined, error };
    }
  }
}

function readAll(wire: Uint8Array, chunk: number): Uint8Array[] {
  const reader = new StreamReader();
  const out: Uint8Array[] = [];
  for (let at = 0; at < wire.length; at += chunk) out.push(...reader.push(wire.subarray(at, at + chunk)));
  reader.finish();
  return out;
}

describe('the reader, on the shared vectors', () => {
  for (const v of VECTORS) {
    for (const chunk of [1, 7, 1 << 20]) {
      it(`${v.ok ? 'takes' : 'refuses'} ${v.name} in pieces of ${chunk} bytes`, () => {
        const read = () => readAll(bytesOf(v.wire), chunk);
        if (!v.ok) return expect(read).toThrow(StreamError);
        expect(hex(concat(...read()))).toBe(v.bytes);
      });
    }
  }

  it('passes a piece on as soon as it checks out, before the rest arrives', () => {
    const valid = bytesOf(VECTORS[0].wire);
    const reader = new StreamReader();
    const head = valid.length - 32 - 'worldbcd'.length;
    expect(reader.push(valid.subarray(0, head)).map((c) => new TextDecoder().decode(c))).toEqual(['hello ']);
  });
});

describe('viewStream', () => {
  const answer = (wire: string) => {
    node.answer = () => ({ status: 200, bytes: bytesOf(wire), contentType: STREAM });
  };

  for (const v of VECTORS) {
    it(`${v.ok ? 'yields and returns' : 'rejects'} ${v.name}`, async () => {
      answer(v.wire);
      const { chunks, view, error } = await drain(client().viewStream('app', 'read', {}));
      if (!v.ok) return expect(error).toBeInstanceOf(StreamError);
      expect(hex(concat(...chunks))).toBe(v.bytes);
      expect(view).toEqual({ size: v.bytes!.length / 2, sha256: v.sha256 });
    });
  }

  it('posts the method and args, and a minIndex as a stale read', async () => {
    answer(VECTORS[0].wire);
    await drain(client().viewStream('app', 'read', { k: 1 }));
    await drain(client().viewStream('app', 'read', { k: 1 }, { minIndex: 7 }));
    expect(node.requests.map((r) => [r.head.method, r.head.path, r.body])).toEqual([
      ['POST', '/apps/app/views', { method: 'read', args: { k: 1 } }],
      ['POST', '/apps/app/views', { method: 'read', args: { k: 1 }, minIndex: 7, consistency: 'stale' }],
    ]);
  });

  it('rejects a view that answered a value', async () => {
    node.answer = () => ({ status: 200, json: { output: 1 } });
    const { error } = await drain(client().viewStream('app', 'read', {}));
    expect(error).toBeInstanceOf(StreamError);
  });

  it('throws the node refusal as a typed error', async () => {
    node.answer = () => ({ status: 503, json: { error: 'NOT_CAUGHT_UP', message: 'behind' } });
    const { error } = await drain(client().viewStream('app', 'read', {}, { minIndex: 9 }));
    expect(error).toBeInstanceOf(CalimeroError);
    expect((error as CalimeroError).code).toBe('NOT_CAUGHT_UP');
  });

  describe('a 429 under the stream cap', () => {
    const capped = (after?: string) => ({
      status: 429,
      json: { error: 'RATE_LIMITED', message: 'too many streams' },
      headers: after === undefined ? [] : ([['retry-after', after]] as Array<[string, string]>),
    });
    const valid = VECTORS.find((v) => v.name === 'valid') as Vector;

    it('is sent again after the stated wait, before any byte', async () => {
      let capsLeft = 2;
      node.answer = () => (capsLeft-- > 0 ? capped('0') : { status: 200, bytes: bytesOf(valid.wire), contentType: STREAM });
      const { view, error } = await drain(client().viewStream('app', 'read', {}));
      expect(error).toBeUndefined();
      expect(view?.size).toBe(14);
      expect(node.requests).toHaveLength(3);
    });

    it('gives up after the tries bound with the node error', async () => {
      node.answer = () => capped('0');
      const { error } = await drain(client().viewStream('app', 'read', {}));
      expect((error as CalimeroError).code).toBe('RATE_LIMITED');
      expect(node.requests).toHaveLength(THROTTLE_TRIES);
    });

    it.each([[undefined], ['31'], ['soon']])('is not sent again for Retry-After %s', async (after) => {
      node.answer = () => capped(after);
      const { error } = await drain(client().viewStream('app', 'read', {}));
      expect((error as CalimeroError).code).toBe('RATE_LIMITED');
      expect(node.requests).toHaveLength(1);
    });
  });
});
