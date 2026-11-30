/**
 * `AiClient.complete`: one request through the generated Private Inference client, then
 * its result read until it lands. Synthetic data only.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { AiClient } from './ai.js';
import { InferenceClient, type Answer, type Completion } from './ai/client.js';

const ANSWER: Answer = {
  message: { role: 'assistant', content: 'Hello.' },
  finish_reason: 'stop',
  usage: { prompt_tokens: 3, completion_tokens: 2, total_tokens: 5 },
};
const completion = (status: string, more: Partial<Completion> = {}): Completion => ({
  requestId: 'req-1',
  model: 'm',
  status,
  answer: null,
  error: null,
  createdAt: '1',
  ...more,
});

/** A transport answering `complete` with `req-1` and each `result` with the next of `results`. */
function transport(...results: Completion[]) {
  const calls: unknown[] = [];
  const views: unknown[] = [];
  const apps = {
    call: async (args: unknown) => (calls.push(args), { result: 'req-1', index: 3 }),
    view: async (args: unknown) => (views.push(args), { result: results.length > 1 ? results.shift() : results[0], index: 3 }),
  };
  return { ai: new AiClient(new InferenceClient({ apps }, 'inf-1')), calls, views };
}
const failure = (p: Promise<unknown>) => p.then(() => undefined, (e: unknown) => e);

beforeEach(() => vi.useFakeTimers());
afterEach(() => vi.useRealTimers());

describe('AiClient.complete', () => {
  it('sends the chat request and answers the assistant message and usage', async () => {
    const { ai, calls, views } = transport(completion('done', { answer: ANSWER }));
    const answer = ai.complete('m', [{ role: 'user', content: 'Hi' }], { max_tokens: 64, temperature: 0.2 });
    await vi.runAllTimersAsync();
    expect(await answer).toEqual(ANSWER);
    expect(calls).toEqual([
      {
        app: 'inf-1',
        method: 'complete',
        args: {
          request: {
            model: 'm',
            messages: [{ role: 'user', content: 'Hi' }],
            max_tokens: 64,
            temperature: 0.2,
            tools: null,
            tool_choice: null,
            stream: null,
            callback: null,
          },
        },
      },
    ]);
    expect(views).toEqual([{ app: 'inf-1', method: 'result', args: { requestId: 'req-1' }, consistency: 'strong' }]);
  });

  it('reads the result again, backing off, while it is pending', async () => {
    const { ai, views } = transport(completion('pending'), completion('pending'), completion('done', { answer: ANSWER }));
    const answer = ai.complete('m', [{ role: 'user', content: 'Hi' }]);
    await vi.advanceTimersByTimeAsync(249);
    expect(views).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(1);
    expect(views).toHaveLength(2);
    await vi.advanceTimersByTimeAsync(500);
    expect(views).toHaveLength(3);
    expect(await answer).toEqual(ANSWER);
  });

  it('throws why a failed request failed', async () => {
    const { ai } = transport(completion('failed', { error: 'model overloaded' }));
    const error = failure(ai.complete('m', [{ role: 'user', content: 'Hi' }]));
    await vi.runAllTimersAsync();
    expect(String(await error)).toMatch(/req-1 failed: model overloaded/);
  });

  it('gives up after timeoutMs, naming the request to read later', async () => {
    const { ai, views } = transport(completion('pending'));
    const error = failure(ai.complete('m', [{ role: 'user', content: 'Hi' }], { timeoutMs: 10_000 }));
    await vi.runAllTimersAsync();
    expect(String(await error)).toMatch(/req-1 is still pending after 10000 ms/);
    expect(views.length).toBeLessThan(10);
  });
});
