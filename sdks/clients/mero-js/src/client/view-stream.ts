/**
 * Reading a view that answers a stream of byte parts, as core's `Client::view_stream_to` does:
 * each part is handed on as it checks out, so a caller sees a prefix of the answer before the
 * trailer has confirmed the whole.
 */

import { refusal, routePath, type NodeTransport } from '../runtime/transport.js';
import { StreamError, STREAM_CONTENT_TYPE, StreamReader } from '../sealed/stream.js';

export interface ViewStreamOptions {
  /** Read on a node that applied this log index, else `503 NOT_CAUGHT_UP`. */
  minIndex?: number;
  signal?: AbortSignal;
}

/** What a streamed view delivered, as proven by its record and trailer. */
export interface StreamedView {
  size: number;
  /** SHA-256 of the bytes streamed, hex. */
  sha256: string;
}

/**
 * Call the view `method` of app `app`, which answers byte parts, and yield them as each one checks
 * out: a whole segment against its stored hash, ranged bytes only by the closing hash. Yielded
 * bytes may be a prefix until the generator returns the {@link StreamedView}; on rejection discard
 * them. A failed check is a {@link StreamError}; the node's refusal is the transport's typed error.
 */
export async function* viewStream(
  transport: Pick<NodeTransport, 'exchange'>,
  app: string,
  method: string,
  args: unknown,
  options: ViewStreamOptions = {},
): AsyncGenerator<Uint8Array, StreamedView> {
  const body: Record<string, unknown> = { method, args };
  if (options.minIndex !== undefined) Object.assign(body, { minIndex: options.minIndex, consistency: 'stale' });
  const response = await transport.exchange('POST', routePath('apps/{app}/views', { app }), {
    body,
    retry: true,
    throttle: true,
    signal: options.signal,
  });
  if (!response.ok) throw await refusal(response);
  if (response.headers.get('content-type') !== STREAM_CONTENT_TYPE) {
    await response.body?.cancel();
    throw new StreamError('BAD_ANSWER', 'the view answered a value, not a stream');
  }
  const reader = new StreamReader();
  const chunks = response.body?.getReader();
  try {
    while (chunks) {
      const { done, value } = await chunks.read();
      if (done) break;
      yield* reader.push(value);
    }
  } finally {
    await chunks?.cancel().catch(() => undefined);
  }
  return reader.finish();
}
