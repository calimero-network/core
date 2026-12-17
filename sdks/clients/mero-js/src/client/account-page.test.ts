/**
 * The account page's hand-off: the box the node seals (core's `account_page::seal`, done here
 * the same way) opens with the app's one-time key for its request alone, and
 * `finishAccountPage` uses the session it carries.
 */

import { describe, expect, it } from "vitest";

import { b64url } from "../runtime/passkey.js";
import {
  ACCOUNT_PAGE_SEAL_INFO,
  accountPageReturn,
  holdSealKey,
  newSealKey,
  openAccountPageBox,
  readOpened,
  withoutAccountPageReturn,
} from "./account-page.js";
import { CalimeroClient, CalimeroError } from "./calimero-client.js";

const ECDH = { name: "ECDH", namedCurve: "P-256" } as const;

/** What the node does: ECDH with a fresh key, HKDF-SHA256, AES-256-GCM with `state` as AAD. */
async function seal(
  to: string,
  state: string,
  plain: unknown,
): Promise<string> {
  const eph = await crypto.subtle.generateKey(ECDH, true, ["deriveBits"]);
  const pub = await crypto.subtle.importKey(
    "raw",
    Uint8Array.from(
      atob(
        to.replace(/-/g, "+").replace(/_/g, "/") +
          "=".repeat((4 - (to.length % 4)) % 4),
      ),
      (c) => c.charCodeAt(0),
    ),
    ECDH,
    false,
    [],
  );
  const shared = await crypto.subtle.deriveBits(
    { name: "ECDH", public: pub },
    eph.privateKey,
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
    ["encrypt"],
  );
  const iv = crypto.getRandomValues(new Uint8Array(12));
  const ct = new Uint8Array(
    await crypto.subtle.encrypt(
      { name: "AES-GCM", iv, additionalData: new TextEncoder().encode(state) },
      key,
      new TextEncoder().encode(JSON.stringify(plain)),
    ),
  );
  const epk = new Uint8Array(
    await crypto.subtle.exportKey("raw", eph.publicKey),
  );
  return b64url(new Uint8Array([...epk, ...iv, ...ct]));
}

const answer = {
  v: 1,
  accountId: "acc1",
  sessionToken: "tok",
  expiresAt: 1_900_000_000,
  refreshToken: "ref",
  nodeUrl: "https://node.example",
  nodes: ["https://node.example"],
  package: "com.example.notes",
  mode: "signUp",
};

describe("the account page hand-off", () => {
  it("opens with its key and request only", async () => {
    const ours = await newSealKey();
    const box = await seal(ours.publicKey, "1.abc", answer);
    expect(
      readOpened(await openAccountPageBox(ours.privateKey, "1.abc", box))
        .session.accountId,
    ).toBe("acc1");
    await expect(
      openAccountPageBox(ours.privateKey, "1.other", box),
    ).rejects.toThrow();
    const other = await newSealKey();
    await expect(
      openAccountPageBox(other.privateKey, "1.abc", box),
    ).rejects.toThrow();
  });

  it("reads the return in the fragment", () => {
    expect(accountPageReturn("https://app.example/x#state=1.a&box=QQ")).toEqual(
      { requestId: "1.a", box: "QQ" },
    );
    expect(
      accountPageReturn("https://app.example/x#state=1.a&cancelled=1"),
    ).toEqual({ requestId: "1.a", cancelled: true });
    expect(accountPageReturn("https://app.example/x")).toBeNull();
    expect(
      withoutAccountPageReturn("https://app.example/x?a=1#state=1.a&box=QQ"),
    ).toBe("https://app.example/x?a=1");
  });

  it("refuses an answer of another version", () => {
    expect(() => readOpened({ ...answer, v: 2 })).toThrow();
  });

  it("finishAccountPage uses the session, and refuses a request this page did not start", async () => {
    const client = new CalimeroClient({
      baseUrl: "https://node.example",
      policy: { allowMock: true },
    });
    const ours = await newSealKey();
    holdSealKey("1.mine", ours.privateKey);
    const box = await seal(ours.publicKey, "1.mine", answer);
    const done = await client.finishAccountPage({
      href: `https://app.example/#state=1.mine&box=${box}`,
    });
    expect(done?.status).toBe("signedIn");
    expect(client.session?.accountId).toBe("acc1");
    await expect(
      client.finishAccountPage({
        href: `https://app.example/#state=1.theirs&box=${box}`,
      }),
    ).rejects.toBeInstanceOf(CalimeroError);
    // Used once: the key is forgotten.
    await expect(
      client.finishAccountPage({
        href: `https://app.example/#state=1.mine&box=${box}`,
      }),
    ).rejects.toBeInstanceOf(CalimeroError);
  });
});
