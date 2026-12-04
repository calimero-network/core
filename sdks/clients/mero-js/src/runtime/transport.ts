/**
 * The runtime every route of a Calimero node is sent through: the part of
 * this client that is not a route.
 *
 * A route layer (the one generated from the node's OpenAPI document:
 * `createRouteClient` and `createRoutes` in `../api`, which {@link CalimeroClient}
 * exposes) knows a method, a path and what the route takes and answers.
 * Everything else is here, behind one call, {@link Transport.request}:
 *
 * - the sealed channel to each node, opened only after the node's attestation
 *   passed the caller's policy (`../sealed`, `./attestation`);
 * - the credential (an API key or a session), and the session's refresh when a
 *   node answers `401` to it;
 * - moving to another node of the cluster on `421 WRONG_NODE`, and failing
 *   over when one stays unavailable to a call or a view (`503` retries);
 * - the `412 CONFIRM_REQUIRED` step-up: the passkey's assertion over the
 *   node's challenge, sent with the same body again;
 * - error mapping (a refusal is a typed {@link CalimeroError}) and
 *   server-sent event decoding.
 *
 * Paths are relative to the node (`apps/{app}/intents`, a leading `/` is
 * dropped); {@link routePath} fills a path template with encoded segments.
 */

import { SealedTransportError, createSealedFetch } from '../sealed/sealed.js';
import { hex } from '../crypto/internal.js';
import { Unanswered, verifyNode, type NodePolicy, type NodeVerification } from './attestation.js';
import { orderNodes, readDirectory } from './directory.js';
import {
  CalimeroError,
  ConfirmRequired,
  LoginRequired,
  UnavailableError,
  WrongNode,
  errorFrom,
} from './errors.js';
import { b64url, type PasskeyProvider, type PasskeyUserVerification } from './passkey.js';
import type { SessionHolder } from './holder.js';
import { passkeyConfirm, type ConfirmChallenge } from './passkey.js';
import type { components } from '../generated/api.js';

/** A signed-in session: what sign-up, sign-in and a refresh answer. */
export type CalimeroSession = components['schemas']['Session'];

/**
 * Where a node stands with the client's check: `refused` failed verification, `unreachable`
 * gave no answer (retried on next use).
 */
export type NodeVerificationState =
  | { status: 'checking'; url: string }
  | ({ status: 'verified' } & NodeVerification)
  | { status: 'refused' | 'unreachable'; url: string; reason: string; checkedAt: number };

/** One server-sent event: `data` parsed as JSON when it is. */
export interface NodeEvent {
  id: string;
  kind: string;
  data: unknown;
}

/**
 * How a call or a view is sent again while the node is unavailable: with
 * the same key, after a backoff that starts at `baseDelayMs` and doubles up to
 * `maxDelayMs`, no jitter, at most `retries` times. The defaults are the Rust
 * client's: 6 retries, 200 ms doubling, at most 2 s (about 9 s in all, past a
 * leader election).
 */
export interface RetryOptions {
  /** Retries after the first attempt. Default 6. */
  retries?: number;
  /** The first backoff; each retry doubles it. Default 200 ms. */
  baseDelayMs?: number;
  /** The longest backoff. Default 2 s. */
  maxDelayMs?: number;
}

export const THROTTLE_TRIES = 4; // sends of a request a node's concurrency cap (`429` with `Retry-After`) may take
export const THROTTLE_MAX_WAIT_SECONDS = 30; // the longest `Retry-After` waited out; a longer one is thrown at once

export const DEFAULT_RETRY = { retries: 6, baseDelayMs: 200, maxDelayMs: 2000 } as const;

/** The backoff before retry `retry` (0 for the first): `baseDelayMs` doubling, at most `maxDelayMs`. */
export function retryDelayMs(retry: number, options: { baseDelayMs: number; maxDelayMs: number }): number {
  return Math.min(options.baseDelayMs * 2 ** retry, options.maxDelayMs);
}

/** The wait a `Retry-After` header states, in ms, or `undefined` when it is missing, not whole seconds or too long. */
function throttleWaitMs(header: string | null): number | undefined {
  if (header === null || !/^\d+$/.test(header)) return undefined;
  const seconds = Number(header);
  return seconds <= THROTTLE_MAX_WAIT_SECONDS ? seconds * 1000 : undefined;
}

/** The HTTP methods the node's routes use. */
export type HttpMethod = 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE';

/** A query parameter's value; `undefined` and `null` leave it out, an array repeats it. */
export type QueryValue = string | number | boolean | null | undefined;

/** What a request carries beyond its method and path. */
export interface RequestOptions {
  /** Query parameters, appended to the path (encoded here). */
  query?: Record<string, QueryValue | QueryValue[]>;
  /** A JSON body. */
  body?: unknown;
  /** A raw body instead of JSON (a bundle, a package, a blob). */
  bytes?: Uint8Array;
  /** The raw body's content type. Default `application/wasm`. */
  contentType?: string;
  /** Headers sent beside the credential and content type. */
  headers?: Record<string, string>;
  /**
   * Answers a `412 CONFIRM_REQUIRED`: the passkey asserts over the node's
   * challenge and the same JSON body is sent again with `confirm`. Without
   * one the `412` reaches the caller as {@link ConfirmRequired}.
   */
  passkey?: PasskeyProvider;
  /** The user verification the step-up asks for when the node names none. Default `required`. */
  userVerification?: PasskeyUserVerification;
  /**
   * Retries for a call or a view: `true` sends it again while the node
   * answers `503` or cannot be reached, then fails over to the next node;
   * `'once'` sends it exactly once (a confirmed attempt, whose challenge is
   * single-use). Only for a JSON body that carries its own idempotency key,
   * or a read.
   */
  retry?: boolean | 'once';
  /**
   * With `retry`, a `429` that carries a whole-second `Retry-After` of at most
   * {@link THROTTLE_MAX_WAIT_SECONDS} is sent again after it, up to {@link THROTTLE_TRIES}
   * sends; any other `429` is the answer.
   */
  throttle?: boolean;
  /** Aborts the request (and a stream), and the step-up's passkey prompt. */
  signal?: AbortSignal;
  /** Aborts only the step-up's passkey prompt, not the requests around it. Default `signal`. */
  promptSignal?: AbortSignal;
}

/**
 * What a route layer calls. Every method sends through the attested, sealed
 * channel of the node in use, with the credential held now. A refusal (any
 * status other than 2xx) is thrown as a typed {@link CalimeroError}
 * ({@link errorFrom}); a transport failure as the error that caused it.
 */
export interface Transport {
  /** The response to `method path`, status 2xx; its body is not read. */
  request(method: HttpMethod, path: string, options?: RequestOptions): Promise<Response>;
  /** {@link request}'s JSON body (`{}` for an empty one). */
  json<T = Record<string, unknown>>(method: HttpMethod, path: string, options?: RequestOptions): Promise<T>;
  /** A server-sent event stream on `GET path`, until the stream ends or `signal` aborts. */
  events(path: string, options?: Pick<RequestOptions, 'query' | 'signal'>): AsyncGenerator<NodeEvent>;
}

/** How {@link NodeTransport} reaches a cluster's nodes. */
export interface NodeTransportOptions {
  /** One node of the cluster: the one the transport talks to first. */
  baseUrl: string;
  /** Other nodes of the same cluster, in the order to move to them. */
  nodes?: string[];
  /** What every node must attest to before anything is sent to it. */
  policy: NodePolicy;
  /** Fetch that carries attestation and envelopes. Defaults to global `fetch`. */
  fetch?: typeof fetch;
  /** How calls and views retry a 503 or a failed connection. */
  retry?: RetryOptions;
  /**
   * The device key sessions are bound to ({@link SessionHolder}): each refresh
   * carries its proof, and a sign-in through the client binds the session to it.
   * In a browser, {@link browserSessionHolder}.
   */
  holder?: SessionHolder;
  /**
   * Send an app's calls to its leader, once a node named it ({@link LEADER_HEADER}), when that
   * answers faster than through the node in use, which forwards them ({@link LeaderRoute}): a
   * client near the leader skips the forward, one far from it keeps its nearby node. The
   * leader is attested under `policy` first, as any node is; one that cannot be reached or
   * answers `421` is forgotten. Views always go to the node in use. Default `false`.
   */
  followLeaders?: boolean;
}

/**
 * The response header in which a node that relayed a request names the nodes that hold the
 * organization or app it named, the one that answered first
 * ([Clients are sent to a holder](https://calimero-network.github.io/core/protocol/write-path/#clients-are-sent-to-a-holder)).
 */
export const HOLDERS_HEADER = 'x-calimero-holders';

/** Most organizations and apps whose holder a transport remembers; past it, it forgets them all and learns them again. */
export const MAX_HOLDER_HINTS = 1024;

/**
 * What a request is about, as `calimero-client`'s `Request::subject` keys it: `org:{org}` for a
 * route under `orgs/{org}` or a `POST apps` whose body names `org`, `app:{app}` for one under
 * `apps/{app}`; `undefined` for any other.
 */
export function subjectOf(method: string, path: string, body: unknown): string | undefined {
  const [kind, id] = path.replace(/^\/+/, '').split('?')[0].split('/');
  if ((kind === 'orgs' || kind === 'apps') && id) return `${kind === 'orgs' ? 'org' : 'app'}:${id}`;
  if (kind === 'apps' && id === undefined && method === 'POST') {
    const org = (body as { org?: unknown } | undefined)?.org;
    return typeof org === 'string' && org !== '' ? `org:${org}` : undefined;
  }
  return undefined;
}

/** Whether a request may be sent again to another node after one failed to answer it: a read, or a call {@link resendable} says may. */
export function safeToResend(method: string, body: unknown): boolean {
  return method === 'GET' || method === 'HEAD' || resendable(body);
}

/** A node's base URL as a hint names it (`http` or `https`, no trailing `/`), or `undefined`. */
function nodeUrlOf(named: string): string | undefined {
  try {
    const parsed = new URL(named);
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') return undefined;
    return parsed.toString().replace(/\/+$/, '');
  } catch {
    return undefined;
  }
}

/**
 * The response header in which a replica that does not lead an app names the node that
 * does, on a call it answered (forwarded)
 * ([Clients are sent to the leader](https://calimero-network.github.io/core/protocol/write-path/#clients-are-sent-to-the-leader)).
 */
export const LEADER_HEADER = 'x-calimero-leader';

/** Most apps whose leader a transport remembers; past it, it forgets them all and learns them again. */
export const MAX_LEADER_HINTS = 256;

/** Most methods of one app a transport sends to its leader; past it, it forgets them and learns them again. */
export const MAX_FOLLOWED_METHODS = 64;

/** Every this many calls of an app, a call goes the way that measured slower, so both measurements stay current. */
export const PROBE_EVERY = 16;

/** The weight of a call's latency in its way's moving average. */
const LATENCY_WEIGHT = 0.2;

/**
 * Where one app's calls go: its leader, or the node in use (which forwards them), whichever
 * answered faster lately, as `calimero-client`'s `Route` decides.
 */
export class LeaderRoute {
  /** The methods a node answered with {@link LEADER_HEADER}: calls, never views. */
  readonly methods = new Set<string>();
  /** Moving averages of a call's latency in ms, through the node in use and to the leader. */
  hereMs: number | undefined;
  leaderMs: number | undefined;
  /** Whether the leader's first call, which opens its channel (attestation, handshake), was left out. */
  private warm = false;
  private sent = 0;

  constructor(readonly leader: string) {}

  /**
   * Whether the next call goes to the leader: until the leader has a measurement, yes; then the
   * way with the lower average, except every {@link PROBE_EVERY}th call, which takes the other.
   */
  toLeader(): boolean {
    this.sent += 1;
    const probe = this.sent % PROBE_EVERY === 0;
    const leaderFaster =
      this.leaderMs === undefined ? true : this.hereMs === undefined ? false : this.leaderMs < this.hereMs;
    return leaderFaster !== probe;
  }

  /** Count a call that took `ms`, to the leader or through the node in use. */
  record(toLeader: boolean, ms: number): void {
    if (toLeader && !this.warm) {
      this.warm = true;
      return;
    }
    const average = toLeader ? this.leaderMs : this.hereMs;
    const next = average === undefined ? ms : average + LATENCY_WEIGHT * (ms - average);
    if (toLeader) this.leaderMs = next;
    else this.hereMs = next;
  }
}

/**
 * The app and method of a call, the requests a leader is worth sending to: `POST
 * apps/{app}/intents` (the body's `method`) or `apps/{app}/methods/{method}`. `undefined` for
 * any other, views included: a replica answers a strong view itself after one small round to
 * the leader, and keeps reads spread across the replicas.
 */
export function leaderCall(method: string, path: string, body: unknown): { app: string; method: string } | undefined {
  if (method !== 'POST') return undefined;
  const match = /^apps\/([^/?]+)\/(intents|methods\/([^/?]+))$/.exec(path);
  if (!match) return undefined;
  const named = match[2] === 'intents' ? (body as { method?: unknown } | undefined)?.method : match[3];
  return typeof named === 'string' && named !== '' ? { app: match[1], method: named } : undefined;
}

/**
 * Whether a call may be sent again to another node after one failed to answer it: it carries
 * its idempotency key (the node answers a second send from the first one's record), and no
 * passkey's approval (`confirm`), whose challenge is single-use.
 */
export function resendable(body: unknown): boolean {
  const b = body as { confirm?: unknown; idempotencyKey?: unknown } | undefined;
  return typeof b?.idempotencyKey === 'string' && b.confirm === undefined;
}

/** Where a transport whose nodes came from the directory re-reads its node list. */
export interface DirectorySource {
  directory: string;
  cluster: string;
  zone: string | undefined;
  random: () => number;
  /** When the listing is due to be read again (ms since the epoch). */
  due: number;
  /** The re-read under way, if any. */
  reading?: Promise<void>;
}

/**
 * The node refuses an envelope past its 64 MiB sealed cap with `413` in the
 * clear, before opening it, so the refusal arrives as the transport's. To the
 * caller it is the API's `TOO_LARGE`, as the Rust client reports it.
 */
function sealedError(error: unknown): unknown {
  if (error instanceof SealedTransportError && error.status === 413) {
    return errorFrom(413, {
      error: 'TOO_LARGE',
      message: error.message.replace(/^Sealed request refused: /, ''),
    });
  }
  return error;
}

/** Read a refused response's body and map it ({@link errorFrom}). */
export async function refusal(response: Response): Promise<CalimeroError> {
  const text = await response.text().catch(() => '');
  let body: unknown = {};
  try {
    body = text ? JSON.parse(text) : {};
  } catch {
    body = { message: text };
  }
  return errorFrom(response.status, body, response.headers.get('retry-after'));
}

/** Server-sent event frames from a response body: `{ id, kind, data }` each, `data` parsed as JSON when it is. */
export async function* sseFrames(body: ReadableStream<Uint8Array>): AsyncGenerator<NodeEvent> {
  const reader = body.getReader();
  const decoder = new TextDecoder();
  let buffer = '';
  for (;;) {
    const { value, done } = await reader.read();
    if (done) return;
    buffer += decoder.decode(value, { stream: true });
    let cut: number;
    while ((cut = buffer.indexOf('\n\n')) >= 0) {
      const frame = buffer.slice(0, cut);
      buffer = buffer.slice(cut + 2);
      let id = '';
      let kind = '';
      let data = '';
      for (const line of frame.split('\n')) {
        if (line.startsWith('id:')) id = line.slice(3).trim();
        else if (line.startsWith('event:')) kind = line.slice(6).trim();
        else if (line.startsWith('data:')) data += line.slice(5).trim();
      }
      if (!kind && !data) continue;
      let parsed: unknown = data;
      try {
        parsed = JSON.parse(data);
      } catch {
        /* plain text */
      }
      yield { id, kind, data: parsed };
    }
  }
}

/**
 * A key for a call the caller gave none, made once so every retry shares it:
 * `node:c-` and 16 random bytes in base64url without padding, as the Rust
 * client mints it. It only has to outlive this client's own retries, so it
 * takes the node's short-lived class: a key starting `node:` is kept 10
 * minutes, a caller's own key 24 hours.
 * `getRandomValues`, not `randomUUID`, which a page outside a secure context lacks.
 */
export function newIdempotencyKey(): string {
  return `node:c-${b64url(crypto.getRandomValues(new Uint8Array(16)))}`;
}

/**
 * `template` (`apps/{app}/export/{ref}`) with each `{name}` replaced by
 * `params[name]`, encoded as one path segment so an id cannot reach another
 * route. A name `params` lacks throws.
 */
export function routePath(template: string, params: Record<string, string | number> = {}): string {
  return template.replace(/\{([^}]+)\}/g, (_, name: string) => {
    const value = params[name];
    if (value === undefined) throw new Error(`no value for path parameter ${name} of ${template}`);
    return encodeURIComponent(String(value));
  });
}

/** `query` as a search string (`?a=1&b=2`), or `''` when it sets nothing. */
export function queryString(query: RequestOptions['query']): string {
  if (!query) return '';
  const search = new URLSearchParams();
  for (const [name, value] of Object.entries(query)) {
    for (const one of Array.isArray(value) ? value : [value]) {
      if (one !== undefined && one !== null) search.append(name, String(one));
    }
  }
  const text = search.toString();
  return text ? `?${text}` : '';
}

/**
 * The ceremonies that mint a session, which {@link NodeTransport} never
 * repeats by itself: a sign-in or sign-up is started again by its caller (with
 * the passkey), and a refresh moves through the nodes in
 * {@link NodeTransport.refresh}. A node answers them `421 WRONG_NODE` before
 * it spends the challenge or the refresh token.
 */
function ceremony(path: string): boolean {
  return path === 'auth/refresh' || path.startsWith('auth/passkey/') || RECOVERY_CEREMONIES.has(path);
}

/** The signed-out halves of an account recovery: a `401` there is the code's, not a session's. */
const RECOVERY_CEREMONIES = new Set(['auth/recovery/begin', 'auth/recovery/start', 'auth/recovery/finish']);

/** The route path a request names: no leading `/`. */
function relative(path: string): string {
  return path.replace(/^\/+/, '');
}

/**
 * The {@link Transport} to one Calimero cluster: its nodes, each attested
 * under one policy before its first request, the credential, and the session's
 * refresh. {@link CalimeroClient} is built on one (`client.transport`); a
 * generated route layer takes one too.
 */
export class NodeTransport implements Transport {
  /** Every node this transport may use, `baseUrl` first (or as the directory last ordered them). */
  private nodeUrls: string[];
  /** The one in use: an index into {@link nodeUrls}. */
  private at = 0;
  /** A sealed fetch per node, each attesting its own node on first use. */
  private readonly channels = new Map<string, typeof fetch>();
  /** The latest attestation check of each node, and the attempt it came from. */
  private readonly checks = new Map<string, NodeVerificationState>();
  private readonly attempts = new Map<string, Promise<unknown>>();
  /** The transport key each node's channel was attested to. */
  private readonly keys = new Map<string, Uint8Array>();
  private readonly policy: NodePolicy;
  /** The unsealed fetch, for the one route served in the clear (`/attestation`). */
  readonly raw: typeof fetch;
  private auth: string | undefined;
  private current: CalimeroSession | undefined;
  /** A visitor through a public link: a credential signed fresh for each request. */
  private visitor: (() => Promise<string>) | undefined;
  /** The refresh under way, which every request that needs one shares. */
  private refreshing: Promise<CalimeroSession> | undefined;
  /** The device key sessions are bound to, if any ({@link NodeTransportOptions.holder}). */
  private holderKey: SessionHolder | undefined;
  /** The backoff between retries, for a caller that retries a request the routes do not. */
  readonly retry: Required<RetryOptions>;
  /** Rejections of the underlying `fetch` itself: the node could not be reached or dropped the connection. */
  private readonly networkFailures = new WeakSet<object>();
  /** The directory the node list came from, if it came from one. */
  private source: DirectorySource | undefined;
  /** Whether calls may go to the leader a node named ({@link NodeTransportOptions.followLeaders}). */
  private followLeaders: boolean;
  /** Each app's leader and where its calls go ({@link LeaderRoute}). */
  private readonly leaders = new Map<string, LeaderRoute>();
  /** The node holding each organization or app a relayed answer named, by {@link subjectOf}. */
  private readonly holders = new Map<string, string>();

  constructor(options: NodeTransportOptions) {
    const trim = (url: string) => url.replace(/\/+$/, '');
    this.nodeUrls = [...new Set([options.baseUrl, ...(options.nodes ?? [])].map(trim))];
    this.policy = options.policy;
    this.retry = { ...DEFAULT_RETRY, ...options.retry };
    this.holderKey = options.holder;
    this.followLeaders = options.followLeaders ?? false;
    const given = options.fetch ?? ((input, init) => fetch(input, init));
    // `fetch` rejects with a `TypeError` when it gets no answer: the connection
    // was refused, reset or dropped before the response. The sealed fetch passes
    // that rejection on unchanged, so it is recognised here, at its source, and
    // not by its type alone (a bad URL is a `TypeError` too, and is not retried).
    const raw: typeof fetch = async (input, init) => {
      try {
        return await given(input, init);
      } catch (error) {
        if (error instanceof TypeError) this.networkFailures.add(error);
        throw error;
      }
    };
    this.raw = raw;
  }

  /** Whether `error` is a host that gave no answer: a `fetch` that failed, or an attestation input left {@link Unanswered}. */
  isNetworkFailure(error: unknown): boolean {
    return (error instanceof TypeError && this.networkFailures.has(error)) || error instanceof Unanswered;
  }

  /** Re-read the node list from `source` when it is due, and after a failover. */
  useDirectory(source: DirectorySource): void {
    this.source = source;
  }

  /** The node requests go to now: `baseUrl`, until a `421 WRONG_NODE` or a failover moved on. */
  get nodeUrl(): string {
    return this.nodeUrls[this.at];
  }

  /** Every node this transport may use, in the order it moves through them. */
  get nodes(): string[] {
    return [...this.nodeUrls];
  }

  /** Send calls to the leader a node names while that is faster, or stop ({@link NodeTransportOptions.followLeaders}). */
  useLeaders(follow: boolean): void {
    this.followLeaders = follow;
    if (!follow) this.leaders.clear();
  }

  /** The node holding `subject` (`org:{org}`, `app:{app}`), if a relay named one. */
  holderOf(subject: string): string | undefined {
    return this.holders.get(subject);
  }

  /**
   * Remember the first holder `response` names for `subject`; one naming the node in use
   * forgets it. An answer that names none leaves what is known.
   */
  private learnHolders(subject: string, response: Response): void {
    const named = response.headers.get(HOLDERS_HEADER);
    if (!named) return;
    const url = named
      .split(',')
      .map((u) => nodeUrlOf(u.trim()))
      .find((u) => u !== undefined);
    if (url === undefined) return;
    if (url === this.nodeUrl) {
      this.holders.delete(subject);
      return;
    }
    if (this.holders.size >= MAX_HOLDER_HINTS && !this.holders.has(subject)) this.holders.clear();
    this.holders.set(subject, url);
  }

  /** `app`'s leader and where its calls go, if a node named one. */
  leaderOf(app: string): LeaderRoute | undefined {
    return this.leaders.get(app);
  }

  /**
   * Remember the leader `response` names for `app` and that `method` is a call worth sending
   * there; another leader than known starts its measurements again, and one naming the node in
   * use forgets the app. An answer that names none leaves what is known.
   */
  private learnLeader(app: string, method: string, response: Response): void {
    const named = response.headers.get(LEADER_HEADER);
    if (!named) return;
    const url = nodeUrlOf(named);
    if (url === undefined) return;
    if (url === this.nodeUrl) {
      this.leaders.delete(app);
      return;
    }
    if (this.leaders.size >= MAX_LEADER_HINTS && !this.leaders.has(app)) this.leaders.clear();
    let route = this.leaders.get(app);
    if (route?.leader !== url) {
      route = new LeaderRoute(url);
      this.leaders.set(app, route);
    }
    if (route.methods.size >= MAX_FOLLOWED_METHODS && !route.methods.has(method)) route.methods.clear();
    route.methods.add(method);
  }

  /** Authenticate every request with an API key. */
  useApiKey(key: string): void {
    this.auth = key;
    this.current = undefined;
    this.visitor = undefined;
  }

  /** Authenticate every request with a credential `bearer` signs fresh (a public link's visitor). */
  useVisitor(bearer: () => Promise<string>): void {
    this.auth = undefined;
    this.current = undefined;
    this.visitor = bearer;
  }

  /** Authenticate every request with `session`, refreshed when a node answers `401` to it. */
  useSession(session: CalimeroSession): void {
    this.auth = session.sessionToken;
    this.current = session;
    this.visitor = undefined;
  }

  /** Bind the sessions signed in from now on to `holder`, and prove it on every refresh ({@link NodeTransportOptions.holder}). */
  useHolder(holder: SessionHolder | undefined): void {
    this.holderKey = holder;
  }

  /** The device key sessions are bound to, if any. */
  get holder(): SessionHolder | undefined {
    return this.holderKey;
  }

  /** Drop the credential: no request after this carries it. */
  signOut(): void {
    this.auth = undefined;
    this.current = undefined;
    this.visitor = undefined;
  }

  get session(): CalimeroSession | undefined {
    return this.current;
  }

  /** @internal The policy nodes are attested under, for the client's own verification (not part of the public API). */
  get nodePolicy(): NodePolicy | undefined {
    return this.policy;
  }

  /** The sealed channel to `url`, attested under the policy before its first request. */
  private channel(url: string): typeof fetch {
    let channel = this.channels.get(url);
    if (!channel) {
      // A channel that has been dropped records nothing: only the one in use speaks for the node.
      const live = () => this.channels.get(url) === sealed;
      let first: Promise<Uint8Array> | undefined;
      const sealed: typeof fetch = createSealedFetch({
        baseUrl: url,
        transportPublicKey: () => {
          const key = first ?? this.attest(url, live);
          first = undefined;
          return key;
        },
        fetch: this.raw,
      });
      this.channels.set(url, sealed);
      first = this.attest(url, live);
      channel = sealed;
    }
    return channel;
  }

  /** Attest node `url` for the channel `live` tells is in use, keeping what the check verified or why it failed. */
  private attest(url: string, live: () => boolean): Promise<Uint8Array> {
    if (!live()) return verifyNode(url, this.policy, this.raw).then(({ key }) => key);
    this.checks.set(url, { status: 'checking', url });
    const attempt: Promise<Uint8Array> = verifyNode(url, this.policy, this.raw).then(
      ({ key, verification }) => {
        if (live()) {
          this.checks.set(url, { status: 'verified', ...verification });
          this.keys.set(url, key);
        }
        return key;
      },
      (error: unknown) => {
        const reason = error instanceof Error ? error.message : String(error);
        const unreachable = this.isNetworkFailure(error);
        if (live()) {
          this.checks.set(url, { status: unreachable ? 'unreachable' : 'refused', url, reason, checkedAt: Date.now() });
          // No answer says nothing about the node: the next use attests on a new channel.
          if (unreachable) this.channels.delete(url);
        }
        throw error;
      },
    );
    // A failure surfaces on the request that needed the key, not as an unhandled rejection.
    attempt.catch(() => undefined);
    this.attempts.set(url, attempt);
    return attempt;
  }

  /** What the client's check of node `url` (a URL from `nodes`; default: the one in use) established; `undefined` before it is first used. */
  verification(url: string = this.nodeUrl): NodeVerificationState | undefined {
    return this.checks.get(url);
  }

  /**
   * Attest `app` on node `url` (a URL from `nodes`; default: the one in use): the record's
   * `appHash` is the one the node bound. Throws on refusal, or when the quote's key is not the channel's.
   */
  async attestApp(app: string, url: string = this.nodeUrl): Promise<NodeVerification> {
    const pinned = this.policy.app === app ? this.policy.appHash : undefined;
    const policy = { ...this.policy, app, appHash: pinned };
    await this.settled(url);
    let attested = await verifyNode(url, policy, this.raw);
    if (!this.sameKey(url, attested.key)) {
      // The node may have restarted: the channel's own check, on a new channel, decides which key requests use.
      this.channels.delete(url);
      await this.settled(url);
      attested = await verifyNode(url, policy, this.raw);
      if (!this.sameKey(url, attested.key)) {
        throw new Error('The node attested the app under another transport key than its channel');
      }
    }
    return attested.verification;
  }

  /** The settled check of node `url`; throws the reason when it failed. */
  private async settled(url: string): Promise<void> {
    const state = await this.verify(url);
    if (state.status === 'refused' || state.status === 'unreachable') throw new Error(state.reason);
  }

  private sameKey(url: string, key: Uint8Array): boolean {
    const channelKey = this.keys.get(url);
    return channelKey !== undefined && hex(channelKey) === hex(key);
  }

  /**
   * Start the check of node `url` if none runs and answer its settled outcome, without a request or a repeat.
   * `checkedAt` is when that check ran; a failure is answered, not thrown.
   */
  async verify(url: string = this.nodeUrl): Promise<NodeVerificationState> {
    this.channel(url);
    for (;;) {
      const attempt = this.attempts.get(url);
      await attempt?.catch(() => undefined);
      if (this.attempts.get(url) === attempt) return this.checks.get(url) as NodeVerificationState;
    }
  }

  /**
   * Move on from node `from` (the one that answered `421 WRONG_NODE`) to the
   * next one. False when there is no other. A request that saw the same node
   * refuse after another request moved on already does not move again.
   */
  private moveOn(from: string): boolean {
    if (this.nodeUrls.length < 2) return false;
    if (this.nodeUrl === from) this.at = (this.at + 1) % this.nodeUrls.length;
    return true;
  }

  /**
   * Fail over from node `from`, where a request's retries ran out, to the next
   * node it has not `tried`. False when it has tried them all. A request whose
   * node another request moved away from already goes to that node, if untried.
   */
  private failOver(from: string, tried: Set<string>): boolean {
    if (this.nodeUrl !== from && !tried.has(this.nodeUrl)) return true;
    const count = this.nodeUrls.length;
    for (let step = 1; step < count; step++) {
      const next = (this.at + step) % count;
      if (!tried.has(this.nodeUrls[next])) {
        this.at = next;
        this.reread();
        return true;
      }
    }
    return false;
  }

  /**
   * Read the node list again from the directory, in the background: the node
   * in use stays first, then the directory's order; a node no longer listed is
   * dropped. A failed read is ignored. One read at a time.
   */
  private reread(): void {
    const source = this.source;
    if (!source || source.reading) return;
    source.reading = readDirectory(source.directory, source.cluster, this.raw)
      .then((listing) => {
        const current = this.nodeUrl;
        const listed = orderNodes(listing.nodes, source.zone, source.random);
        this.nodeUrls = [current, ...listed.filter((url) => url !== current)];
        this.at = 0;
        source.due = Date.now() + listing.refreshAfterSeconds * 1000;
      })
      .catch(() => undefined)
      .finally(() => {
        source.reading = undefined;
      });
  }

  /**
   * Send one request to the node in use, with the credential held now, and
   * answer the response, whatever its status. {@link send} judges it.
   */
  private async once(method: string, path: string, options: RequestOptions): Promise<Response> {
    const headers: Record<string, string> = { ...options.headers };
    const auth = this.visitor ? await this.visitor() : this.auth;
    if (auth) headers.authorization = `Bearer ${auth}`;
    let payload: BodyInit | undefined;
    if (options.bytes) {
      headers['content-type'] = options.contentType ?? 'application/wasm';
      payload = options.bytes as unknown as BodyInit;
    } else if (options.body !== undefined) {
      headers['content-type'] = 'application/json';
      payload = JSON.stringify(options.body);
    }
    if (this.source && Date.now() >= this.source.due) this.reread();
    const sendTo = async (url: string) => {
      try {
        return await this.channel(url)(`${url}/${path}${queryString(options.query)}`, {
          method,
          headers,
          body: payload,
          signal: options.signal,
        });
      } catch (error) {
        throw sealedError(error);
      }
    };
    // To a node holding what the request names, once a relay named one; else the node in use.
    const subject = subjectOf(method, path, options.body);
    const sendHinted = async () => {
      if (subject === undefined) return sendTo(this.nodeUrl);
      const holder = this.holders.get(subject);
      if (holder !== undefined) {
        try {
          const response = await sendTo(holder);
          if (response.status !== 421) {
            this.learnHolders(subject, response);
            return response;
          }
          this.holders.delete(subject);
          if (!safeToResend(method, options.body)) return response;
        } catch (error) {
          this.holders.delete(subject);
          if (!safeToResend(method, options.body) || options.signal?.aborted) throw error;
        }
      }
      const response = await sendTo(this.nodeUrl);
      this.learnHolders(subject, response);
      return response;
    };
    const call = this.followLeaders ? leaderCall(method, path, options.body) : undefined;
    if (call === undefined) return sendHinted();
    const route = this.leaders.get(call.app);
    if (route?.methods.has(call.method) && route.toLeader()) {
      // A leader that cannot be reached or refuses (`421`) is forgotten, and the call goes to
      // the node in use when sending it twice is safe.
      const started = Date.now();
      try {
        const response = await sendTo(route.leader);
        if (response.status !== 421) {
          route.record(true, Date.now() - started);
          this.learnLeader(call.app, call.method, response);
          return response;
        }
        this.leaders.delete(call.app);
        if (!resendable(options.body)) return response;
      } catch (error) {
        this.leaders.delete(call.app);
        if (!resendable(options.body) || options.signal?.aborted) throw error;
      }
    }
    const started = Date.now();
    const response = await sendHinted();
    this.learnLeader(call.app, call.method, response);
    if (response.ok) this.leaders.get(call.app)?.record(false, Date.now() - started);
    return response;
  }

  /**
   * {@link once}, answering what a lost issuing node or a node on the wrong
   * release does to a session: a successful response, or the refusal as a
   * typed error ({@link errorFrom}).
   *
   * - `401 UNAUTHENTICATED` to a request that carried a session: the node that
   *   signed the session may be gone, replaced, or out of reach of the node
   *   asked, which any node of the cluster answers with a refresh. The
   *   transport refreshes once, shared by every request that needs it at the
   *   same time ({@link refresh}), and repeats the request once. A refresh that
   *   is refused surfaces as {@link LoginRequired}.
   * - `421 WRONG_NODE`: this node's release may not serve the account. The
   *   transport moves to the next node it knows and repeats the request once;
   *   with none, the {@link WrongNode} reaches the caller.
   *
   * Repeating is safe even for a request that is not idempotent: the node
   * answers `401` and `421` when it judges the credential, before it reads what
   * the request asks, so the first attempt ran nothing. The exceptions are the
   * ceremonies that mint a session ({@link ceremony}), never repeated here.
   */
  private async send(method: string, path: string, options: RequestOptions): Promise<Response> {
    const response = await this.answer(method, path, options);
    if (!response.ok) throw await refusal(response);
    return response;
  }

  /**
   * {@link send}'s answer, a refusal included: the response after the
   * session's refresh and the move past a `421 WRONG_NODE`, whatever its
   * status. The generated route layer reads a refusal itself.
   */
  private async answer(method: string, path: string, options: RequestOptions): Promise<Response> {
    let refreshed = false;
    let moved = false;
    for (;;) {
      const [token, at] = [this.auth, this.nodeUrl];
      const response = await this.once(method, path, options);
      if (response.ok || (response.status !== 401 && response.status !== 421)) return response;
      const error = await refusal(response.clone());
      if (error instanceof WrongNode && !moved) {
        moved = true;
        if (this.moveOn(at) && !ceremony(path)) continue;
      } else if (error instanceof LoginRequired && !refreshed && this.mayRefresh(token, path)) {
        refreshed = true;
        await this.renew(token as string);
        continue;
      }
      return response;
    }
  }

  /** Whether a `401` to a request sent with `token` is one a refresh may answer. */
  private mayRefresh(token: string | undefined, path: string): boolean {
    return token !== undefined && this.current !== undefined && !ceremony(path);
  }

  /**
   * A fresh session in place of the one `token` belonged to: by the refresh
   * another request already made, or by one this request starts.
   */
  private async renew(token: string): Promise<void> {
    if (this.auth !== token) return;
    await this.refresh();
  }

  private async read<T>(method: string, path: string, options: RequestOptions): Promise<T> {
    const response = await this.send(method, path, options);
    const text = await response.text();
    return (text ? JSON.parse(text) : {}) as T;
  }

  /**
   * {@link read} for a call or a view: while the node answers 503 or
   * cannot be reached, the same request, with the same idempotency key, is sent
   * again after {@link retryDelayMs} (or the pause the node asked for, if
   * longer), at most `retries` times. Every other answer is final.
   *
   * When a node's retries run out, the request fails over to the next node the
   * transport knows and its retries start again there, with the same key: the
   * key is kept in the app's replicated log, so the cluster answers it once
   * whichever node it reaches. Each node is tried once per request. The last
   * failure surfaces as {@link UnavailableError}: the node's 503, or reason
   * `network` for a connection that failed, whose `committed` is `'unknown'`.
   *
   * `once` sends the request exactly once, to the node in use (a confirmed
   * attempt, whose challenge is single-use).
   */
  private async retried<T>(method: string, path: string, options: RequestOptions, once: boolean): Promise<T> {
    const response = await this.answerRetried(method, path, options, once);
    if (!response.ok) throw await refusal(response);
    const text = await response.text();
    return (text ? JSON.parse(text) : {}) as T;
  }

  /**
   * {@link retried}'s answer: the last response, a refusal included (a `503`
   * whose retries ran out on every node too). A connection that failed on the
   * last node rejects with {@link UnavailableError} (reason `network`).
   */
  private async answerRetried(method: string, path: string, options: RequestOptions, once: boolean): Promise<Response> {
    const retries = once ? 0 : this.retry.retries;
    const tried = new Set<string>();
    let throttled = 0;
    for (;;) {
      let unavailable: UnavailableError | undefined;
      let last: Response | undefined;
      let node = this.nodeUrl;
      for (let attempt = 0; ; attempt++) {
        node = this.nodeUrl;
        tried.add(node);
        try {
          const response = await this.answer(method, path, options);
          if (response.status === 429 && options.throttle) {
            const wait = throttleWaitMs(response.headers.get('retry-after'));
            if (wait === undefined || ++throttled >= THROTTLE_TRIES) return response;
            await new Promise((resolve) => setTimeout(resolve, wait));
            attempt--; // a throttle wait does not spend a 503 retry
            continue;
          }
          if (response.status !== 503) return response;
          last = response;
          unavailable = (await refusal(response.clone())) as UnavailableError;
        } catch (error) {
          if (error instanceof TypeError && this.networkFailures.has(error)) {
            last = undefined;
            unavailable = new UnavailableError('NETWORK', `the node could not be reached: ${error.message}`, {}, undefined, error);
          } else throw error;
        }
        if (attempt >= retries) break;
        const backoff = retryDelayMs(attempt, this.retry);
        await new Promise((resolve) => setTimeout(resolve, Math.max(backoff, (unavailable.retryAfter ?? 0) * 1000)));
      }
      if (once || !this.failOver(node, tried)) {
        if (last) return last;
        throw unavailable;
      }
    }
  }

  /**
   * One request to a route, answered whatever its status: the runtime's part
   * (sealing, the session and its refresh, `421 WRONG_NODE`, and with
   * `options.retry` the `503` retries and failover) and nothing of the route's.
   * A refusal is the node's response, for the caller to read; a connection
   * that failed rejects as `fetch` did (with `retry`, as
   * {@link UnavailableError} once the retries ran out). The generated route
   * layer (`createRouteClient`) sends through this.
   */
  exchange(method: HttpMethod, path: string, options: RequestOptions = {}): Promise<Response> {
    const relativePath = relative(path);
    if (!options.retry) return this.answer(method, relativePath, options);
    return this.answerRetried(method, relativePath, options, options.retry === 'once');
  }

  /**
   * One JSON request, retried as `options.retry` says. The confirmed attempt
   * of a step-up (`body.confirm` set) goes out exactly once.
   */
  private attempt<T>(method: string, path: string, options: RequestOptions): Promise<T> {
    if (!options.retry) return this.read<T>(method, path, options);
    const confirming = (options.body as { confirm?: unknown } | undefined)?.confirm !== undefined;
    return this.retried<T>(method, path, options, options.retry === 'once' || confirming);
  }

  /**
   * {@link attempt}, answering a `412 CONFIRM_REQUIRED` with `passkey`'s
   * assertion over the node's challenge: the same body again, with `confirm`.
   * Without a passkey the `412` reaches the caller as {@link ConfirmRequired}.
   */
  private async confirmed<T>(method: string, path: string, options: RequestOptions): Promise<T> {
    const { passkey } = options;
    try {
      return await this.attempt<T>(method, path, options);
    } catch (error) {
      if (!(error instanceof ConfirmRequired) || !passkey) throw error;
      const challenge = error.details as ConfirmChallenge;
      const assertion = await passkeyConfirm(passkey, {
        userVerification: options.userVerification,
        signal: options.promptSignal ?? options.signal,
      })(challenge, { request: new Request(`${this.nodeUrl}/${path}`, { method }) });
      const body = { ...(options.body as Record<string, unknown>), confirm: { challengeId: challenge.challengeId, assertion } };
      return this.attempt<T>(method, path, { ...options, body });
    }
  }

  request(method: HttpMethod, path: string, options: RequestOptions = {}): Promise<Response> {
    return this.send(method, relative(path), options);
  }

  json<T = Record<string, unknown>>(method: HttpMethod, path: string, options: RequestOptions = {}): Promise<T> {
    return this.confirmed<T>(method, relative(path), options);
  }

  async *events(path: string, options: Pick<RequestOptions, 'query' | 'signal'> = {}): AsyncGenerator<NodeEvent> {
    const response = await this.send('GET', relative(path), options);
    if (!response.body) throw new CalimeroError(response.status, 'EVENTS', 'the event stream has no body');
    yield* sseFrames(response.body);
  }

  /**
   * `GET path` in the clear, from the node in use: only for the route a node
   * serves unsealed (`attestation`), and never with the credential.
   */
  async unsealed(path: string, options: Pick<RequestOptions, 'query'> = {}): Promise<Response> {
    const response = await this.inTheClear(path, options);
    if (!response.ok) throw await refusal(response);
    return response;
  }

  /**
   * {@link unsealed}'s answer, a refusal included: `GET path` in the clear,
   * without the credential, for the routes a node serves unsealed
   * (`attestation`, `health`).
   */
  inTheClear(path: string, options: Pick<RequestOptions, 'query' | 'signal'> = {}): Promise<Response> {
    return this.raw(`${this.nodeUrl}/${relative(path)}${queryString(options.query)}`, { signal: options.signal });
  }

  /**
   * Swap the refresh token for a new session, on whichever node the transport
   * uses: any node of the cluster takes it. A refresh token is used once, so
   * requests made while one refresh is under way share it rather than sending
   * the same token again (which would revoke the session).
   */
  refresh(): Promise<CalimeroSession> {
    if (!this.refreshing) {
      const pending = this.exchangeRefresh();
      this.refreshing = pending;
      const clear = () => {
        if (this.refreshing === pending) this.refreshing = undefined;
      };
      pending.then(clear, clear);
    }
    return this.refreshing;
  }

  private async exchangeRefresh(): Promise<CalimeroSession> {
    const current = this.current;
    if (!current) throw new Error('no session to refresh');
    let session: CalimeroSession | undefined;
    // A node that may not serve the account answers `421 WRONG_NODE` before it
    // spends the refresh token, so the same token goes to the next
    // node (`send` moved there already): once per node, at most.
    for (let tried = 1; session === undefined; tried++) {
      try {
        // A holder's proof goes with every refresh: a token bound to its key
        // needs it, and the node ignores it for any other.
        const holderProof = this.holderKey ? await this.holderKey.prove(current.refreshToken) : undefined;
        session = await this.json<CalimeroSession>('POST', 'auth/refresh', {
          body: holderProof ? { refreshToken: current.refreshToken, holderProof } : { refreshToken: current.refreshToken },
        });
      } catch (error) {
        if (!(error instanceof WrongNode) || tried >= this.nodeUrls.length) throw error;
      }
    }
    // A sign-in or another session taken while this one was refreshing wins.
    if (this.current === current) this.useSession(session);
    return session;
  }
}

/**
 * A {@link NodeTransport} to the cluster named `cluster`, its node list read
 * from the node directory (`directory`), those in `zone` first, each group in
 * weighted-random order, and read again in the background after a failover
 * and once the listing's `refreshAfterSeconds` passed.
 */
export async function directoryTransport(options: {
  cluster: string;
  policy: NodePolicy;
  directory: string;
  zone?: string;
  fetch?: typeof fetch;
  retry?: RetryOptions;
  random?: () => number;
  followLeaders?: boolean;
}): Promise<NodeTransport> {
  const random = options.random ?? Math.random;
  const fetcher = options.fetch ?? ((input, init) => fetch(input, init));
  const listing = await readDirectory(options.directory, options.cluster, fetcher);
  const [baseUrl, ...nodes] = orderNodes(listing.nodes, options.zone, random);
  const transport = new NodeTransport({
    baseUrl,
    nodes,
    policy: options.policy,
    fetch: options.fetch,
    retry: options.retry,
    followLeaders: options.followLeaders,
  });
  transport.useDirectory({
    directory: options.directory,
    cluster: options.cluster,
    zone: options.zone,
    random,
    due: Date.now() + listing.refreshAfterSeconds * 1000,
  });
  return transport;
}
