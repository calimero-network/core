/**
 * The node's account page, from an app: the app sends its user to a page the node serves to
 * sign up or sign in with the account's own passkey (never one made on the app's page), and
 * gets back a session bound to its package and to its holder key, sealed to a one-time key
 * only this page holds.
 *
 * 1. {@link CalimeroClient.openAccountPage}: a fresh P-256 seal key, `POST /account/requests`
 *    with the holder's key and the seal key, then the page is opened (redirect by default; a
 *    popup with `navigate: url => window.open(url)`).
 * 2. The page sends the person back to `returnTo#state=<requestId>&box=<sealed>` (or
 *    `&cancelled=1`). {@link CalimeroClient.finishAccountPage} opens the box with the seal key
 *    and uses the session, as `signUp` does.
 *
 * The box: `base64url(epk ‖ iv ‖ ciphertext)`, ECDH P-256 with the ephemeral key `epk`,
 * HKDF-SHA256 (empty salt, info {@link ACCOUNT_PAGE_SEAL_INFO}), AES-256-GCM with the UTF-8
 * request id as additional data. Node side: `crates/node/src/account_page.rs` in core;
 * [The account page](https://calimero-network.github.io/core/protocol/consent-page/#the-account-page).
 */

import { b64url, fromB64url } from "../runtime/passkey.js";
import type { ApiAnswer } from "../routes/types.js";
import type { operations } from "../generated/api.js";

/** The HKDF info the node seals the answer under (core's `account_page::SEAL_INFO`). */
export const ACCOUNT_PAGE_SEAL_INFO = "calimero.account-page.v1";

/** The version of the sealed answer's JSON (`v`) this client reads. */
export const ACCOUNT_PAGE_SEALED_VERSION = 1;

/** The `sessionStorage` key {@link CalimeroClient.openAccountPage} keeps the request and its seal key under. */
export const ACCOUNT_PAGE_STORAGE_KEY = "calimero.account-page";

/** The bytes of the ephemeral key at the start of a box: an uncompressed P-256 point. */
const EPK_BYTES = 65;
/** The bytes of the AES-GCM nonce after it. */
const IV_BYTES = 12;

const ECDH = { name: "ECDH", namedCurve: "P-256" } as const;

/** `POST /account/requests`, without the keys the client adds. */
export type AccountPageRequest = Omit<
  operations["account_page_create"]["requestBody"]["content"]["application/json"],
  "holderKey" | "sealKey"
>;

/** The node's answer: the request, its page and when it lapses. */
export type AccountPageStarted = ApiAnswer<"account_page_create">;

/** How {@link CalimeroClient.openAccountPage} opens the page. */
export interface OpenAccountPageOptions {
  /** Sends the browser to the page's `url`; by default `window.location.assign`. A popup: `url => window.open(url)`. */
  navigate?: (url: string) => void;
}

/** What the page handed back, opened. */
export interface AccountPageSession {
  accountId: string;
  sessionToken: string;
  expiresAt: number;
  refreshToken: string;
}

/** {@link CalimeroClient.finishAccountPage}'s answer. */
export type AccountPageReturn =
  | {
      status: "signedIn";
      mode: "signUp" | "signIn";
      session: AccountPageSession;
      /** The package the session is bound to. */
      package: string;
      /** The node that signed the session, and the cluster's other API origins. */
      nodeUrl: string;
      nodes: string[];
    }
  | { status: "cancelled"; requestId: string };

/** What the page put on `returnTo`, or `null` when `href` carries none. */
export function accountPageReturn(
  href: string | URL,
):
  | { requestId: string; box: string }
  | { requestId: string; cancelled: true }
  | null {
  const url = typeof href === "string" ? new URL(href) : href;
  const q = new URLSearchParams(url.hash.replace(/^#/, ""));
  const requestId = q.get("state");
  if (!requestId) return null;
  if (q.get("cancelled") === "1") return { requestId, cancelled: true };
  const box = q.get("box");
  return box ? { requestId, box } : null;
}

/** `href` without the page's fragment. */
export function withoutAccountPageReturn(href: string | URL): string {
  const url = new URL(String(href));
  url.hash = "";
  return url.toString();
}

/** A one-time seal key: its private half (extractable, to survive the redirect) and the public point the node seals to. */
export async function newSealKey(): Promise<{
  privateKey: CryptoKey;
  publicKey: string;
}> {
  const pair = await crypto.subtle.generateKey(ECDH, true, ["deriveBits"]);
  const raw = new Uint8Array(
    await crypto.subtle.exportKey("raw", pair.publicKey),
  );
  return { privateKey: pair.privateKey, publicKey: b64url(raw) };
}

/**
 * Open `box` with `sealKey` for request `state`: the JSON the node sealed. Throws when the
 * box was sealed to another key or for another request.
 */
export async function openAccountPageBox(
  sealKey: CryptoKey,
  state: string,
  box: string,
): Promise<Record<string, unknown>> {
  const bytes = fromB64url(box);
  if (bytes.length <= EPK_BYTES + IV_BYTES)
    throw new Error("the account page answer is too short");
  const epk = await crypto.subtle.importKey(
    "raw",
    bytes.slice(0, EPK_BYTES),
    ECDH,
    false,
    [],
  );
  const shared = await crypto.subtle.deriveBits(
    { name: "ECDH", public: epk },
    sealKey,
    256,
  );
  const hk = await crypto.subtle.importKey("raw", shared, "HKDF", false, [
    "deriveKey",
  ]);
  const key = await crypto.subtle.deriveKey(
    {
      name: "HKDF",
      hash: "SHA-256",
      salt: new Uint8Array(),
      info: new TextEncoder().encode(ACCOUNT_PAGE_SEAL_INFO),
    },
    hk,
    { name: "AES-GCM", length: 256 },
    false,
    ["decrypt"],
  );
  const plain = await crypto.subtle.decrypt(
    {
      name: "AES-GCM",
      iv: bytes.slice(EPK_BYTES, EPK_BYTES + IV_BYTES),
      additionalData: new TextEncoder().encode(state),
    },
    key,
    bytes.slice(EPK_BYTES + IV_BYTES),
  );
  return JSON.parse(new TextDecoder().decode(plain)) as Record<string, unknown>;
}

/** The request this tab started and its seal key, kept across the redirect. */
export interface StoredAccountPage {
  requestId: string;
  sealKey: JsonWebKey;
}

/** A seal key kept in memory by this page, for a popup's return read in the same tab. */
const held = new Map<string, CryptoKey>();

export function holdSealKey(requestId: string, key: CryptoKey): void {
  held.set(requestId, key);
}

export async function sealKeyFor(
  requestId: string,
  stored: StoredAccountPage | undefined,
): Promise<CryptoKey | undefined> {
  const inMemory = held.get(requestId);
  if (inMemory) return inMemory;
  if (!stored || stored.requestId !== requestId) return undefined;
  return crypto.subtle.importKey("jwk", stored.sealKey, ECDH, false, [
    "deriveBits",
  ]);
}

export function forgetSealKey(requestId: string): void {
  held.delete(requestId);
}

/** The session and facts in an opened answer, checked for shape. */
export function readOpened(
  opened: Record<string, unknown>,
): Extract<AccountPageReturn, { status: "signedIn" }> {
  const str = (k: string) => {
    const v = opened[k];
    if (typeof v !== "string" || !v)
      throw new Error(`the account page answer has no ${k}`);
    return v;
  };
  if (opened.v !== ACCOUNT_PAGE_SEALED_VERSION)
    throw new Error(
      `the account page answer's version ${String(opened.v)} is not one this client reads`,
    );
  const expiresAt = opened.expiresAt;
  if (typeof expiresAt !== "number")
    throw new Error("the account page answer has no expiresAt");
  const mode = opened.mode === "signIn" ? "signIn" : "signUp";
  return {
    status: "signedIn",
    mode,
    session: {
      accountId: str("accountId"),
      sessionToken: str("sessionToken"),
      expiresAt,
      refreshToken: str("refreshToken"),
    },
    package: str("package"),
    nodeUrl: str("nodeUrl"),
    nodes: Array.isArray(opened.nodes)
      ? opened.nodes.filter((n): n is string => typeof n === "string")
      : [],
  };
}
