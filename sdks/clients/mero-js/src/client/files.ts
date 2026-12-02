/**
 * Downloading a file, as core's `Client::export_file_to` does: over the sealed
 * channel the node answers the file's segment list, then each segment's bytes,
 * and nothing it says is believed until it checks out against the requested id.
 */

import { concat, fromHex, fromHexUnsized, hex } from "../crypto/internal.js";
import {
  ExportError,
  SEGMENT_BYTES,
  SegmentReader,
  fileId,
} from "../sealed/file.js";
import { routePath, type Transport } from "../runtime/transport.js";
import type { AppsRoutes } from "../generated/methods.js";

export { ExportError, type ExportErrorCode } from "../sealed/file.js";

/** Where an export writes the file's bytes, in order. A `WritableStreamDefaultWriter` fits. */
export interface FileSink {
  write(chunk: Uint8Array): Promise<void> | void;
}

/** What an export wrote, as proven against the file's mark. */
export interface ExportedFile {
  size: number;
  /** SHA-256 of the content, hex. */
  sha256: string;
}

type ExportTransport = Pick<Transport, "request"> &
  Pick<AppsRoutes, "exportsExport">;

function hexField(value: unknown, label: string, bytes?: number): Uint8Array {
  if (typeof value !== "string")
    throw new ExportError("BAD_ANSWER", `the node answered a bad ${label}`);
  try {
    return bytes === undefined
      ? fromHexUnsized(value, label)
      : fromHex(value, label, bytes);
  } catch {
    throw new ExportError("BAD_ANSWER", `the node answered a bad ${label}`);
  }
}

/** The answer's fields, checked for shape; whether they name the requested file is checked after. */
function checked(answer: unknown) {
  const a = answer as Record<string, unknown> | null;
  if (typeof a !== "object" || a === null)
    throw new ExportError("BAD_ANSWER", "the node answered a bad export");
  if (typeof a.app !== "string")
    throw new ExportError("BAD_ANSWER", "the node answered a bad app");
  if (
    typeof a.size !== "number" ||
    !Number.isSafeInteger(a.size) ||
    a.size < 0
  ) {
    throw new ExportError("BAD_ANSWER", "the node answered a bad size");
  }
  if (!Array.isArray(a.segments))
    throw new ExportError("BAD_ANSWER", "the node answered a bad segment list");
  return {
    app: a.app,
    size: a.size,
    named: hexField(a.id, "file id", 32),
    // A file sealed before 1.0.0-rc.41 is named by the id it has now; `aliasOf` is the old one asked for.
    aliasOf:
      a.aliasOf === undefined || a.aliasOf === null
        ? undefined
        : hex(hexField(a.aliasOf, "old file id", 32)),
    segments: a.segments.map((h) => hexField(h, "segment hash", 32)),
    sha256: hex(hexField(a.sha256, "sha256", 32)),
  };
}

const aborted = () => new ExportError("ABORTED", "the export was aborted");

/** A segment's bytes, refusing one longer than a whole segment before buffering it, and stopping on `signal`. */
async function readSegment(
  response: Response,
  signal?: AbortSignal,
): Promise<Uint8Array> {
  const declared = Number(response.headers.get("content-length"));
  if (Number.isFinite(declared) && declared > SEGMENT_BYTES) {
    await response.body?.cancel();
    throw new ExportError(
      "TOO_LARGE",
      "a segment is longer than a whole segment",
    );
  }
  if (!response.body) return new Uint8Array();
  const reader = response.body.getReader();
  const stop = () => void reader.cancel();
  signal?.addEventListener("abort", stop);
  const parts: Uint8Array[] = [];
  let total = 0;
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      total += value.length;
      if (total > SEGMENT_BYTES) {
        await reader.cancel();
        throw new ExportError(
          "TOO_LARGE",
          "a segment is longer than a whole segment",
        );
      }
      parts.push(value);
    }
  } finally {
    signal?.removeEventListener("abort", stop);
  }
  if (signal?.aborted) throw aborted();
  return concat(...parts);
}

/**
 * Write the content of file `id` (64 hex) of app `app` to `sink`, one segment
 * at a time. The segment list is checked to hash to `id` first, each segment
 * against its hash and length before any of it reaches `sink`, and the size and
 * SHA-256 of the whole against the file's record at the end. On rejection,
 * discard what `sink` received: it is authentic but may be a prefix of the
 * file. A failed check is an {@link ExportError}; a refusal by the node is the
 * transport's own error.
 */
export async function exportFileTo(
  transport: ExportTransport,
  app: string,
  id: string,
  sink: FileSink,
  signal?: AbortSignal,
): Promise<ExportedFile> {
  try {
    return await exportChecked(transport, app, id, sink, signal);
  } catch (error) {
    if (signal?.aborted && !(error instanceof ExportError)) throw aborted();
    throw error;
  }
}

async function exportChecked(
  transport: ExportTransport,
  app: string,
  id: string,
  sink: FileSink,
  signal?: AbortSignal,
): Promise<ExportedFile> {
  const answer = checked(
    await transport.exportsExport({ app, id }, { signal }),
  );
  const { segments, named } = answer;
  const requested = hex(named) === id || answer.aliasOf === id;
  if (
    segments.length === 0 ||
    hex(await fileId(segments)) !== hex(named) ||
    !requested
  ) {
    throw new ExportError(
      "NOT_THE_FILE",
      `the node answered segments that are not the file ${id}`,
    );
  }
  const reader = new SegmentReader(segments);
  for (let k = 0; k < segments.length; k += 1) {
    if (signal?.aborted) throw aborted();
    // The generated segment method buffers the whole body, so this stays on the streaming request.
    const response = await transport.request(
      "GET",
      routePath("apps/{app}/files/{id}/segments/{k}", { app, id, k }),
      {
        signal,
      },
    );
    const segment = await reader.push(await readSegment(response, signal));
    if (segment.length > 0) await sink.write(segment);
  }
  reader.finishExpecting(answer.size, answer.sha256);
  return { size: answer.size, sha256: answer.sha256 };
}

/** The content of file `id` of app `app`, in memory. Prefer {@link exportFileTo} for a large file. */
export async function exportFile(
  transport: ExportTransport,
  app: string,
  id: string,
  signal?: AbortSignal,
): Promise<Uint8Array> {
  const chunks: Uint8Array[] = [];
  await exportFileTo(
    transport,
    app,
    id,
    { write: (chunk) => void chunks.push(chunk) },
    signal,
  );
  return concat(...chunks);
}
