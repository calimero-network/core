/**
 * callWithBody against a stand-in node: the byte body, the args and key headers, the retry
 * of a 503 under one key, and the node's refusals. Synthetic data only.
 */

import { afterAll, beforeAll, beforeEach, describe, expect, it } from 'vitest';

import { StandInNode } from '../../tests/support/stand-in-node.js';
import { fromB64url } from '../runtime/passkey.js';
import { THROTTLE_TRIES } from '../runtime/transport.js';
import { CalimeroClient, CalimeroError, UnavailableError } from './index.js';

const node = new StandInNode();
beforeAll(() => node.start());
afterAll(() => node.stop());
beforeEach(() => {
  node.requests.length = 0;
  node.answer = () => ({ status: 200, json: { output: 'ok' } });
});

const client = () =>
  new CalimeroClient({
    baseUrl: node.url,
    policy: { allowMock: true },
    retry: { retries: 2, baseDelayMs: 1, maxDelayMs: 2 },
  });
const header = (name: string, i = node.requests.length - 1) => node.requests[i].head.headers.find(([n]) => n === name)?.[1];
const BYTES = new TextEncoder().encode('hello bytes');

describe('callWithBody', () => {
  it('posts the bytes to the method with the args in a header', async () => {
    const answer = await client().callWithBody('app', 'put', { name: 'a b' }, BYTES);
    expect(answer).toEqual({ output: 'ok' });
    const { head, body } = node.requests[0];
    expect([head.method, head.path]).toEqual(['POST', '/apps/app/methods/put']);
    expect(header('content-type')).toBe('application/octet-stream');
    expect(body).toEqual({ raw: 'hello bytes' });
    expect(JSON.parse(new TextDecoder().decode(fromB64url(header('x-calimero-args') as string)))).toEqual({ name: 'a b' });
  });

  it('sends a Blob and an ArrayBuffer as the same bytes', async () => {
    await client().callWithBody('app', 'put', {}, new Blob([BYTES]));
    await client().callWithBody('app', 'put', {}, BYTES.buffer.slice(0) as ArrayBuffer);
    expect(node.requests.map((r) => r.body)).toEqual([{ raw: 'hello bytes' }, { raw: 'hello bytes' }]);
  });

  it('mints a key when none is given and sends the caller own key as is', async () => {
    await client().callWithBody('app', 'put', {}, BYTES);
    expect(header('idempotency-key')).toMatch(/^node:c-/);
    await client().callWithBody('app', 'put', {}, BYTES, { idempotencyKey: 'mine' });
    expect(header('idempotency-key')).toBe('mine');
  });

  it('sends a 503 again with the same key and bytes', async () => {
    let busy = 1;
    node.answer = () => (busy-- > 0 ? { status: 503, json: { error: 'BYTES_UNAVAILABLE', message: 'busy' } } : { status: 200, json: { output: 'ok' } });
    await client().callWithBody('app', 'put', {}, BYTES);
    expect(node.requests).toHaveLength(2);
    expect(header('idempotency-key', 1)).toBe(header('idempotency-key', 0));
    expect(node.requests[1].body).toEqual({ raw: 'hello bytes' });
  });

  it('throws UnavailableError once the retries run out', async () => {
    node.answer = () => ({ status: 503, json: { error: 'BYTES_UNAVAILABLE', message: 'busy' } });
    await expect(client().callWithBody('app', 'put', {}, BYTES)).rejects.toBeInstanceOf(UnavailableError);
    expect(node.requests).toHaveLength(3);
  });

  it('throws the node refusal as a typed error and does not retry it', async () => {
    node.answer = () => ({ status: 400, json: { error: 'NO_BODY_EXPECTED', message: 'no body' } });
    const error = await client().callWithBody('app', 'get', {}, BYTES).catch((e: unknown) => e);
    expect(error).toBeInstanceOf(CalimeroError);
    expect((error as CalimeroError).code).toBe('NO_BODY_EXPECTED');
    expect(node.requests).toHaveLength(1);
  });

  it('encodes the app and method as path segments', async () => {
    await client().callWithBody('a/b', 'm n', {}, BYTES);
    expect(node.requests[0].head.path).toBe('/apps/a%2Fb/methods/m%20n');
  });

  describe('a 429 under a concurrency cap', () => {
    const capped = (after?: string) => ({
      status: 429,
      json: { error: 'TOO_MANY_BODIES', message: 'too many bodies' },
      headers: after === undefined ? [] : ([['retry-after', after]] as Array<[string, string]>),
    });

    it('is sent again after the stated wait, under the same key', async () => {
      let capsLeft = 2;
      node.answer = () => (capsLeft-- > 0 ? capped('0') : { status: 200, json: { output: 'ok' } });
      await client().callWithBody('app', 'put', {}, BYTES);
      expect(node.requests).toHaveLength(3);
      expect(new Set(node.requests.map((_, i) => header('idempotency-key', i))).size).toBe(1);
    });

    it('gives up after the tries bound with the node error', async () => {
      node.answer = () => capped('0');
      const error = await client().callWithBody('app', 'put', {}, BYTES).catch((e: unknown) => e);
      expect((error as CalimeroError).code).toBe('TOO_MANY_BODIES');
      expect(node.requests).toHaveLength(THROTTLE_TRIES);
    });

    it.each([[undefined], ['31'], ['soon']])('is not sent again for Retry-After %s', async (after) => {
      node.answer = () => capped(after);
      const error = await client().callWithBody('app', 'put', {}, BYTES).catch((e: unknown) => e);
      expect((error as CalimeroError).code).toBe('TOO_MANY_BODIES');
      expect(node.requests).toHaveLength(1);
    });
  });
});
