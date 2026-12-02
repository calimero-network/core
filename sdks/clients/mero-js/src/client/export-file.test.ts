import { describe, expect, it } from "vitest";

import { concat, hex } from "../crypto/internal.js";
import { SEGMENT_BYTES, fileId } from "../sealed/file.js";
import type { Transport } from "../runtime/transport.js";
import type { AppsRoutes } from "../generated/methods.js";
import { ExportError, exportFile, exportFileTo } from "./files.js";

const sha = async (data: Uint8Array) =>
  new Uint8Array(await crypto.subtle.digest("SHA-256", data));
function plain(len: number): Uint8Array {
  const out = new Uint8Array(len);
  for (let i = 0; i < len; i += 1) out[i] = i % 251;
  return out;
}

/** A file as a node holds it: its content cut into 16 MiB segments, its id and its export answer. */
interface File {
  app: string;
  id: string;
  content: Uint8Array;
  segments: Uint8Array[];
  answer: Record<string, unknown>;
}

async function file(len: number, app = "app-1"): Promise<File> {
  const content = plain(len);
  const segments: Uint8Array[] = [];
  for (let at = 0; at < len || segments.length === 0; at += SEGMENT_BYTES) {
    segments.push(content.subarray(at, Math.min(len, at + SEGMENT_BYTES)));
  }
  const hashes = await Promise.all(segments.map(sha));
  const id = hex(await fileId(hashes));
  return {
    app,
    id,
    content,
    segments,
    answer: {
      app,
      id,
      size: len,
      sha256: hex(await sha(content)),
      segments: hashes.map(hex),
    },
  };
}

const small = await file(70_000);
const empty = await file(0);
const big = await file(SEGMENT_BYTES + 5);

/** A node holding `f`: its export answer (changeable) and its segments (each replaceable). */
function node(
  f: File,
  change: (answer: Record<string, unknown>) => void = () => {},
  segment: (k: number) => Uint8Array = (k) => f.segments[k],
  respond?: () => Response,
) {
  const calls: string[] = [];
  const signals: unknown[] = [];
  const args: Record<string, unknown>[] = [];
  const answer = structuredClone(f.answer);
  change(answer);
  const transport = {
    exportsExport: async (
      a: Record<string, unknown>,
      options?: { signal?: unknown },
    ) => {
      calls.push(`POST apps/${String(a.app)}/files/${String(a.id)}/export`);
      signals.push(options?.signal);
      args.push(a);
      return answer;
    },
    request: async (
      method: string,
      path: string,
      options?: { signal?: unknown },
    ) => {
      calls.push(`${method} ${path}`);
      signals.push(options?.signal);
      if (respond) return respond();
      return new Response(segment(Number(path.split("/").pop())));
    },
  } as unknown as Pick<Transport, "request"> &
    Pick<AppsRoutes, "exportsExport">;
  return { transport, calls, signals, args };
}

function sink() {
  const chunks: Uint8Array[] = [];
  return {
    chunks,
    write: (chunk: Uint8Array) => void chunks.push(chunk),
    total: () => chunks.reduce((n, c) => n + c.length, 0),
    bytes: () => concat(...chunks),
  };
}

const codeOf = (promise: Promise<unknown>) =>
  promise.then(
    () => "resolved",
    (e: unknown) =>
      e instanceof ExportError ? e.code : `not an ExportError: ${String(e)}`,
  );

const run = (
  n: ReturnType<typeof node>,
  f: File,
  out = sink(),
  signal?: AbortSignal,
) => exportFileTo(n.transport, f.app, f.id, out, signal);

describe("exportFileTo", () => {
  it("writes a one-segment file and proves it", async () => {
    const n = node(small);
    const out = sink();
    expect(await run(n, small, out)).toEqual({
      size: small.content.length,
      sha256: small.answer.sha256,
    });
    expect(out.bytes()).toEqual(small.content);
    expect(n.calls).toEqual([
      `POST apps/app-1/files/${small.id}/export`,
      `GET apps/app-1/files/${small.id}/segments/0`,
    ]);
    expect(n.args).toEqual([{ app: "app-1", id: small.id }]);
  });

  it("writes a file of several segments, one segment at a time", async () => {
    const out = sink();
    await run(node(big), big, out);
    expect(out.chunks.map((c) => c.length)).toEqual([SEGMENT_BYTES, 5]);
    expect(hex(await sha(out.bytes()))).toBe(big.answer.sha256);
  });

  it("writes nothing for an empty file", async () => {
    const out = sink();
    expect(await run(node(empty), empty, out)).toEqual({
      size: 0,
      sha256: empty.answer.sha256,
    });
    expect(out.chunks).toEqual([]);
  });

  it("refuses a segment with wrong bytes before any of them reach the sink", async () => {
    const tampered = small.segments[0].slice();
    tampered[3] ^= 1;
    const out = sink();
    const n = node(
      small,
      () => {},
      () => tampered,
    );
    expect(await codeOf(run(n, small, out))).toBe("TAMPERED");
    expect(out.chunks).toEqual([]);
  });

  it("refuses a short segment before the last", async () => {
    const cut = big.segments[0].subarray(0, 10);
    const out = sink();
    expect(
      await codeOf(
        run(
          node(
            big,
            () => {},
            (k) => (k === 0 ? cut : big.segments[k]),
          ),
          big,
          out,
        ),
      ),
    ).toBe("TAMPERED");
    expect(out.chunks).toEqual([]);
  });

  it("refuses a segment list that does not hash to the id, before fetching a segment", async () => {
    const n = node(
      small,
      (a) => (a.segments = [hex(new Uint8Array(32).fill(7))]),
    );
    expect(await codeOf(run(n, small))).toBe("NOT_THE_FILE");
    expect(n.calls).toHaveLength(1);
  });

  it("writes a file asked for by the old id it had before 1.0.0-rc.41, which the node names as aliasOf", async () => {
    const old = hex(new Uint8Array(32).fill(9));
    const n = node(small, (a) => (a.aliasOf = old));
    const out = sink();
    await exportFileTo(n.transport, small.app, old, out);
    expect(out.bytes()).toEqual(small.content);
  });

  it("refuses an aliasOf that is not the id asked for", async () => {
    const old = hex(new Uint8Array(32).fill(9));
    const n = node(small, (a) => (a.aliasOf = hex(new Uint8Array(32).fill(8))));
    expect(
      await codeOf(exportFileTo(n.transport, small.app, old, sink())),
    ).toBe("NOT_THE_FILE");
  });

  it("refuses a consistent answer for a file other than the one asked for", async () => {
    const n = node(empty);
    await expect(
      exportFileTo(n.transport, small.app, small.id, sink()),
    ).rejects.toThrow("are not the file");
  });

  it("refuses an empty segment list even when it hashes to the requested id", async () => {
    const id = hex(await fileId([]));
    const n = node(small, (a) => {
      a.segments = [];
      a.id = id;
    });
    await expect(
      exportFileTo(n.transport, small.app, id, sink()),
    ).rejects.toThrow("are not the file");
  });

  it("refuses a wrong total SHA-256", async () => {
    const n = node(small, (a) => (a.sha256 = "00".repeat(32)));
    expect(await codeOf(run(n, small))).toBe("TAMPERED");
  });

  it("refuses a wrong total size", async () => {
    const n = node(small, (a) => (a.size = small.content.length + 1));
    await expect(run(n, small)).rejects.toThrow("size and hash");
  });

  it("turns a malformed answer into BAD_ANSWER, never a TypeError", async () => {
    const bad: Array<(a: Record<string, unknown>) => void> = [
      (a) => (a.segments = "nope"),
      (a) => (a.segments = [7]),
      (a) => (a.segments = ["zz"]),
      (a) => (a.app = 5),
      (a) => (a.id = undefined),
      (a) => (a.size = "3"),
      (a) => (a.size = 1.5),
      (a) => (a.size = -1),
      (a) => (a.size = 2 ** 60),
      (a) => (a.sha256 = null),
      (a) => (a.sha256 = "ab"),
    ];
    for (const change of bad)
      expect(await codeOf(run(node(small, change), small))).toBe("BAD_ANSWER");
    const n = node(small);
    n.transport.exportsExport = (async () => null) as never;
    expect(await codeOf(run(n, small))).toBe("BAD_ANSWER");
  });

  it("leaves the node's own refusal as the transport's error", async () => {
    const n = node(small);
    n.transport.exportsExport = (async () => {
      throw new RangeError("refused");
    }) as never;
    expect(await codeOf(run(n, small))).toContain("not an ExportError");
  });
});

describe("exportFile", () => {
  it("returns the bytes", async () => {
    expect(
      await exportFile(node(small).transport, small.app, small.id),
    ).toEqual(small.content);
  });
});

/** A body of `chunk`-sized pieces, `count` of them (forever if 0), counting pulls and noting a cancel. */
function stream(
  chunk: number,
  count: number,
  headers: Record<string, string> = {},
  delayMs = 0,
) {
  const seen = { pulls: 0, cancelled: false };
  const body = new ReadableStream<Uint8Array>({
    async pull(controller) {
      seen.pulls += 1;
      if (delayMs) await new Promise((resolve) => setTimeout(resolve, delayMs));
      if (count && seen.pulls > count) controller.close();
      else controller.enqueue(new Uint8Array(chunk));
    },
    cancel() {
      seen.cancelled = true;
    },
  });
  return { seen, response: () => new Response(body, { headers }) };
}

describe("bounded segment reads", () => {
  it("refuses a declared length past a whole segment without reading the body", async () => {
    const s = stream(1024, 0, { "content-length": String(SEGMENT_BYTES + 1) });
    const out = sink();
    const n = node(small, () => {}, undefined, s.response);
    expect(await codeOf(run(n, small, out))).toBe("TOO_LARGE");
    expect(s.seen.pulls).toBeLessThanOrEqual(1);
    expect(s.seen.cancelled).toBe(true);
    expect(out.chunks).toEqual([]);
  });

  it("stops reading a stream that runs past a whole segment, the last segment included", async () => {
    const s = stream(1 << 20, 0);
    const n = node(small, () => {}, undefined, s.response);
    expect(await codeOf(run(n, small))).toBe("TOO_LARGE");
    expect(s.seen.pulls).toBeLessThan(40);
    expect(s.seen.cancelled).toBe(true);
  });
});

describe("abort", () => {
  it("passes the signal to both requests", async () => {
    const controller = new AbortController();
    const n = node(small);
    await exportFileTo(
      n.transport,
      small.app,
      small.id,
      sink(),
      controller.signal,
    );
    expect(n.signals).toEqual([controller.signal, controller.signal]);
  });

  it("stops a download that never ends", async () => {
    const s = stream(1024, 0, {}, 5);
    const n = node(small, () => {}, undefined, s.response);
    const controller = new AbortController();
    const done = codeOf(
      exportFileTo(n.transport, small.app, small.id, sink(), controller.signal),
    );
    setTimeout(() => controller.abort(), 20);
    expect(await done).toBe("ABORTED");
    expect(s.seen.cancelled).toBe(true);
  });

  it("reports a transport that rejects on abort as ABORTED", async () => {
    const controller = new AbortController();
    const n = node(small);
    n.transport.request = (async () => {
      controller.abort();
      throw new DOMException("aborted", "AbortError");
    }) as never;
    const done = exportFileTo(
      n.transport,
      small.app,
      small.id,
      sink(),
      controller.signal,
    );
    expect(await codeOf(done)).toBe("ABORTED");
  });

  it("does not start when already aborted", async () => {
    const controller = new AbortController();
    controller.abort();
    const n = node(small);
    const done = exportFileTo(
      n.transport,
      small.app,
      small.id,
      sink(),
      controller.signal,
    );
    expect(await codeOf(done)).toBe("ABORTED");
    expect(n.calls.filter((c) => c.startsWith("GET"))).toEqual([]);
  });
});
