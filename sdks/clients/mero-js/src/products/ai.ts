// `Calimero.fromEnv().ai()`: Private Inference in one call, over its generated client.

import type { Answer, ChatRequest, InferenceApi, Message } from './ai/client.js';

const FIRST_WAIT_MS = 250; // the first wait before reading a result again
const MAX_WAIT_MS = 2_000; // the longest wait between reads
const TIMEOUT_MS = 120_000; // how long complete() waits for an answer by default

/** What `complete` sends besides the model and messages, as in the OpenAI chat API. */
export type CompleteOptions = Partial<Pick<ChatRequest, 'max_tokens' | 'temperature' | 'tools' | 'tool_choice'>> & {
  /** How long to wait for the answer (default 2 minutes). */
  timeoutMs?: number;
};

export class AiClient {
  /** `app` is the generated client, for every method `complete` does not cover (`models`, `usage`, ...). */
  constructor(readonly app: InferenceApi) {}

  /** The model's answer to `messages`: its message, why it stopped, and the tokens it used. */
  async complete(model: string, messages: Message[], options: CompleteOptions = {}): Promise<Answer> {
    const { timeoutMs = TIMEOUT_MS, ...chat } = options;
    const request: ChatRequest = { max_tokens: null, temperature: null, tools: null, tool_choice: null, ...chat, model, messages, stream: null, callback: null };
    const requestId = await this.app.complete({ request });
    const deadline = Date.now() + timeoutMs;
    for (let wait = FIRST_WAIT_MS; ; wait = Math.min(wait * 2, MAX_WAIT_MS)) {
      const { answer, status, error } = await this.app.result({ requestId }, { consistency: 'strong' });
      if (answer) return answer;
      if (status === 'failed') throw new Error(`inference request ${requestId} failed: ${error}`);
      if (Date.now() + wait > deadline) {
        throw new Error(`inference request ${requestId} is still pending after ${timeoutMs} ms: read it later with app.result({ requestId })`);
      }
      await new Promise((resolve) => setTimeout(resolve, wait));
    }
  }
}
