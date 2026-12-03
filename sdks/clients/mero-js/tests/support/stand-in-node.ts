/**
 * A stand-in cloud node for client tests: a real local HTTP server speaking mock
 * attestation, the sealed handshake and sealed, streamed answers, as core's cloud
 * node does. Synthetic data only.
 */

import { createServer, type IncomingMessage, type Server, type ServerResponse } from 'node:http';

import { concat, hex } from '../../src/crypto/internal.js';
import { x25519KeyPair, type X25519KeyPair } from '../../src/sealed/noise.js';
import { CAPABILITIES_HEADER, HANDSHAKE_CAPABILITY } from '../../src/sealed/hybrid.js';
import { SEALED_CONTENT_TYPE, transportKeyBinding, type RequestHead } from '../../src/sealed/sealed.js';
import { MOCK_QUOTE_HEADER } from '../../src/runtime/attestation.js';
import { OLD_NODE_HANDSHAKE_READ, answerHandshake } from './sealed-handshake.js';

const utf8 = new TextEncoder();

/** The bundle hash the stand-in's record holds for any app it is asked to attest. */
export const APP_BUNDLE_HASH = new Uint8Array(32).fill(0x11);

/** What the stand-in answers one sealed request with. */
export interface Reply {
  status: number;
  /** A JSON body. */
  json?: unknown;
  /** An event stream: SSE frames written as they come, kept open until the client goes. */
  events?: string[];
  /** Drop the connection after reading the request, answering nothing (`status` is ignored). */
  drop?: boolean;
  /** Raw bytes in place of `json`, served as `contentType`. */
  bytes?: Uint8Array;
  contentType?: string;
  /** Headers sealed with the answer, beside its `content-type`. */
  headers?: Array<[string, string]>;
}

export class StandInNode {
  readonly requests: Array<{ head: RequestHead; body: Record<string, unknown> }> = [];
  /** Event streams the node still has open. */
  openStreams = 0;
  answer: (head: RequestHead, body: Record<string, unknown>) => Reply = () => ({ status: 200, json: {} });
  /**
   * Answer as a node of a release before the hybrid handshake: at most
   * {@link OLD_NODE_HANDSHAKE_READ} bytes of a handshake are read, and a longer
   * one is answered `400 malformed` with the rest unread.
   */
  classicOnly = false;
  /** Sessions opened, and how many of them hybrid. */
  handshakes = 0;
  hybridHandshakes = 0;
  private sessions = new Map<string, { requestKey: CryptoKey; responseKey: CryptoKey }>();
  private server!: Server;
  private transport!: X25519KeyPair;
  url = '';

  async start(): Promise<void> {
    this.transport = await x25519KeyPair();
    this.server = createServer((req, res) => {
      this.route(req, res).catch((error) => {
        res.statusCode = 500;
        res.end(String(error));
      });
    });
    await new Promise<void>((ok) => this.server.listen(0, '127.0.0.1', ok));
    const { port } = this.server.address() as { port: number };
    this.url = `http://127.0.0.1:${port}`;
  }

  /** The node's transport key, as its attestation binds it. */
  get transportKey(): Uint8Array {
    return this.transport.publicKey;
  }

  /** A new transport key, as after a node restart: sessions are gone and the old key is refused. */
  async rotateKey(): Promise<void> {
    this.transport = await x25519KeyPair();
    this.sessions.clear();
  }

  stop(): Promise<void> {
    this.server.closeAllConnections();
    return new Promise((ok) => this.server.close(() => ok()));
  }

  private async route(req: IncomingMessage, res: ServerResponse): Promise<void> {
    const url = new URL(req.url ?? '/', this.url);
    const limit = this.classicOnly && url.pathname === '/sealed/handshake' ? OLD_NODE_HANDSHAKE_READ : Infinity;
    const body = await readAtMost(req, limit);
    if (req.method === 'GET' && url.pathname === '/attestation') return this.attest(url, res);
    if (req.method === 'POST' && url.pathname === '/sealed/handshake') return this.handshake(body, res);
    if (req.method === 'POST' && url.pathname === '/sealed') return this.exchange(body, req, res);
    res.statusCode = 404;
    res.end();
  }

  /** A mock quote binding the asked nonce and the transport key, as a `--dev` node sends; asked for an `app`, it binds its own record's hash. */
  private async attest(url: URL, res: ServerResponse): Promise<void> {
    const nonce = Buffer.from(url.searchParams.get('nonce') ?? '', 'hex');
    const appHash = url.searchParams.has('app') ? APP_BUNDLE_HASH : new Uint8Array(32);
    const suffix = await transportKeyBinding(appHash, this.transport.publicKey);
    const quote = Buffer.concat([Buffer.from(MOCK_QUOTE_HEADER), nonce, Buffer.from(suffix)]).toString('base64');
    res.setHeader('content-type', 'application/json');
    res.end(JSON.stringify({ quote, transportKey: hex(this.transport.publicKey), appHash: hex(appHash), mock: true }));
  }

  private async handshake(body: Uint8Array, res: ServerResponse): Promise<void> {
    const answer = await answerHandshake(this.transport, body, this.classicOnly);
    if ('refused' in answer) {
      res.statusCode = answer.refused.status;
      res.setHeader('content-type', 'application/json');
      res.end(JSON.stringify({ error: { code: answer.refused.code, message: answer.refused.code } }));
      return;
    }
    this.handshakes += 1;
    if (answer.hybrid) this.hybridHandshakes += 1;
    this.sessions.set(hex(answer.sessionId), {
      requestKey: await crypto.subtle.importKey('raw', answer.requestKey, 'AES-GCM', false, ['decrypt']),
      responseKey: await crypto.subtle.importKey('raw', answer.responseKey, 'AES-GCM', false, ['encrypt']),
    });
    res.setHeader('content-type', SEALED_CONTENT_TYPE);
    res.end(answer.reply);
  }

  private async exchange(envelope: Uint8Array, req: IncomingMessage, res: ServerResponse): Promise<void> {
    const header = envelope.slice(0, 25);
    const keys = this.sessions.get(hex(header.slice(1, 17)));
    if (!keys) throw new Error('unknown session');
    const requestId = header.slice(17, 25);
    const iv = (index: number) => {
      const bytes = new Uint8Array(12);
      bytes.set(requestId);
      new DataView(bytes.buffer).setUint32(8, index, false);
      return bytes;
    };
    const inner = new Uint8Array(
      await crypto.subtle.decrypt({ name: 'AES-GCM', iv: iv(0), additionalData: header }, keys.requestKey, envelope.slice(25)),
    );
    const len = new DataView(inner.buffer).getUint32(0, false);
    const head = JSON.parse(new TextDecoder().decode(inner.slice(4, 4 + len))) as RequestHead;
    const text = new TextDecoder().decode(inner.slice(4 + len));
    let body: Record<string, unknown> = {};
    try {
      body = text ? (JSON.parse(text) as Record<string, unknown>) : {};
    } catch {
      body = { raw: text }; // a byte upload (a blob, a bundle)
    }
    this.requests.push({ head, body });
    const reply = this.answer(head, body);
    if (reply.drop) {
      req.socket.destroy();
      return;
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
    res.setHeader('content-type', SEALED_CONTENT_TYPE);
    const contentType = reply.events ? 'text/event-stream' : (reply.contentType ?? 'application/json');
    // A current node names its post-quantum capabilities in every sealed head; one of an earlier release does not.
    const capabilities: Array<[string, string]> = this.classicOnly ? [] : [[CAPABILITIES_HEADER, HANDSHAKE_CAPABILITY]];
    res.write(
      await frame(
        0,
        utf8.encode(
          JSON.stringify({ status: reply.status, headers: [['content-type', contentType], ...(reply.headers ?? []), ...capabilities] }),
        ),
      ),
    );
    if (reply.events) {
      this.openStreams += 1;
      res.on('close', () => {
        this.openStreams -= 1;
      });
      for (const event of reply.events) res.write(await frame(1, utf8.encode(event)));
      return; // open until the client goes
    }
    res.write(await frame(1, reply.bytes ?? utf8.encode(JSON.stringify(reply.json ?? {}))));
    res.end(await frame(2, new Uint8Array()));
    void req;
  }
}

/** The request's body, or its first chunks past `limit`, the rest left unread. */
function readAtMost(req: IncomingMessage, limit: number): Promise<Uint8Array> {
  return new Promise((ok, fail) => {
    const chunks: Buffer[] = [];
    let read = 0;
    const done = () => {
      req.off('data', onData);
      req.off('end', done);
      ok(new Uint8Array(Buffer.concat(chunks)));
    };
    const onData = (chunk: Buffer) => {
      chunks.push(chunk);
      read += chunk.length;
      if (read > limit) {
        req.pause();
        done();
      }
    };
    req.on('data', onData);
    req.on('end', done);
    req.on('error', fail);
  });
}
