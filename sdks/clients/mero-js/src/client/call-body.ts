/**
 * Calling an app method with a byte body, as core's `Client::call_with_body` does: the bytes are
 * the body, the args and idempotency key travel in headers.
 */

import { b64url } from '../runtime/passkey.js';
import { newIdempotencyKey, refusal, routePath, type NodeTransport } from '../runtime/transport.js';
import type { ApiAnswer } from '../routes/types.js';

const ARGS_HEADER = 'x-calimero-args'; // base64url JSON
const KEY_HEADER = 'idempotency-key';

/** What a byte-body call takes. */
export type BodyData = Blob | Uint8Array | ArrayBuffer;

/** What a method answers. */
export type MethodResult = ApiAnswer<'app_method'>;

export interface CallBodyOptions {
  /** Sent as is; one is minted when absent, shared by every retry. */
  idempotencyKey?: string;
  signal?: AbortSignal;
}

/**
 * Call `method` of app `app` with `data` as the request's byte body (at most 16 MiB):
 * the node holds it as a file and the method reads its ref. A `503` is sent again with the same key.
 * The node's refusals (`400 NO_BODY_EXPECTED`, `413`, ...) are the transport's typed errors.
 */
export async function callWithBody(
  transport: Pick<NodeTransport, 'exchange'>,
  app: string,
  method: string,
  args: unknown,
  data: BodyData,
  options: CallBodyOptions = {},
): Promise<MethodResult> {
  const response = await transport.exchange('POST', routePath('apps/{app}/methods/{method}', { app, method }), {
    bytes: data instanceof Blob ? new Uint8Array(await data.arrayBuffer()) : new Uint8Array(data),
    contentType: 'application/octet-stream',
    headers: {
      [ARGS_HEADER]: b64url(new TextEncoder().encode(JSON.stringify(args))),
      [KEY_HEADER]: options.idempotencyKey ?? newIdempotencyKey(),
    },
    retry: true,
    throttle: true,
    signal: options.signal,
  });
  if (!response.ok) throw await refusal(response);
  return (await response.json()) as MethodResult;
}
