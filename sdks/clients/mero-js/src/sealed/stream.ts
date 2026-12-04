/**
 * Reading a view answered as a stream of byte parts, as core's `StreamReader` does: a record
 * naming the pieces, their bytes, then the SHA-256 of those bytes. A whole-segment piece is
 * checked against its listed hash, a ranged one only by the trailer.
 */

import { sha256 } from '@noble/hashes/sha2.js';

import { concat, fromHex, hex } from '../crypto/internal.js';

/** The content type of a view answered as a stream. */
export const STREAM_CONTENT_TYPE = 'application/vnd.calimero.stream';
const SEGMENT_BYTES = 16 * 1024 * 1024; // the most a segment holds
const MAX_RECORD_BYTES = 64 * 1024 * 1024; // the most a client buffers of a stream's record
const HASH_BYTES = 32; // the trailer: SHA-256 of the bytes sent

/** Why a stream was refused locally; a node's own refusal stays the transport's typed error. */
export type StreamErrorCode = 'BAD_ANSWER' | 'TAMPERED';

/** A streamed answer that failed a check here; messages carry no content. */
export class StreamError extends Error {
  constructor(
    readonly code: StreamErrorCode,
    message: string,
  ) {
    super(message);
    this.name = 'StreamError';
  }
}

interface Piece {
  segment: Uint8Array;
  segmentLen: number;
  offset: number;
  len: number;
}

const tampered = (message: string) => new StreamError('TAMPERED', message);
const bad = (message: string) => new StreamError('BAD_ANSWER', message);
const whole = (n: unknown): n is number => typeof n === 'number' && Number.isSafeInteger(n) && n >= 0;

/** The pieces of a stream's record, checked for shape and for adding up to its size. */
function pieces(record: unknown): Piece[] {
  const r = record as { size?: unknown; pieces?: unknown } | null;
  if (typeof r !== 'object' || r === null || !whole(r.size) || !Array.isArray(r.pieces) || r.pieces.length === 0) {
    throw bad("the stream's record is not one");
  }
  let total = 0;
  const out = r.pieces.map((p: Record<string, unknown>): Piece => {
    const { segmentLen, offset, len } = p;
    if (!whole(segmentLen) || !whole(offset) || !whole(len) || segmentLen > SEGMENT_BYTES || offset + len > segmentLen || (len === 0 && segmentLen !== 0)) {
      throw bad("the stream's record names a bad piece");
    }
    let segment: Uint8Array;
    try {
      segment = fromHex(p.segment as string, 'segment hash', HASH_BYTES);
    } catch {
      throw bad("the stream's record names a bad piece");
    }
    total += len;
    return { segment, segmentLen, offset, len };
  });
  if (total !== r.size) throw bad("the stream's record does not add up to its size");
  return out;
}

/**
 * Takes a streamed answer chunk by chunk and gives back the authentic plaintext each completes.
 * Any {@link StreamError} means the answer is not to be trusted. Memory stays at one segment.
 */
export class StreamReader {
  private parts: Uint8Array[] = [];
  private held = 0;
  private record: Piece[] | undefined;
  private piece = 0;
  private hash = sha256.create();
  private done: string | undefined;
  private total = 0;

  /** The plaintext `chunk` completes, in order; throws once the answer fails a check. */
  push(chunk: Uint8Array): Uint8Array[] {
    if (this.done !== undefined && chunk.length > 0) throw tampered('the stream went on past its trailer');
    if (chunk.length > 0) {
      this.parts.push(chunk);
      this.held += chunk.length;
    }
    const out: Uint8Array[] = [];
    while (this.record === undefined ? this.readRecord() : this.readPiece(out)) {
      // each step consumes buffered bytes
    }
    return out;
  }

  /** The stream's total length and SHA-256 (hex) once it ended whole; throws for one cut short. */
  finish(): { size: number; sha256: string } {
    if (this.done === undefined) throw tampered('the stream ended before its trailer');
    return { size: this.total, sha256: this.done };
  }

  private take(n: number): Uint8Array {
    const all = concat(...this.parts);
    this.parts = all.length > n ? [all.subarray(n)] : [];
    this.held -= n;
    return all.subarray(0, n);
  }

  private readRecord(): boolean {
    if (this.held < 4) return false;
    const head = concat(...this.parts);
    const len = new DataView(head.buffer, head.byteOffset, head.byteLength).getUint32(0, false);
    if (len > MAX_RECORD_BYTES) throw bad("the stream's record is too long");
    if (this.held < 4 + len) return false;
    let record: unknown;
    try {
      record = JSON.parse(new TextDecoder().decode(this.take(4 + len).subarray(4)));
    } catch {
      throw bad("the stream's record is not JSON");
    }
    this.record = pieces(record);
    this.total = this.record.reduce((n, p) => n + p.len, 0);
    return true;
  }

  private readPiece(out: Uint8Array[]): boolean {
    const piece = this.record?.[this.piece];
    if (piece === undefined) return this.readTrailer();
    if (this.held < piece.len) return false;
    const bytes = this.take(piece.len);
    if (piece.offset === 0 && piece.len === piece.segmentLen && hex(sha256(bytes)) !== hex(piece.segment)) {
      throw tampered(`segment ${this.piece} is not the one the stream lists`);
    }
    this.hash.update(bytes);
    this.piece += 1;
    if (bytes.length > 0) out.push(bytes);
    return true;
  }

  private readTrailer(): boolean {
    if (this.held < HASH_BYTES) return false;
    const trailer = hex(this.take(HASH_BYTES));
    if (hex(this.hash.clone().digest()) !== trailer) throw tampered('the stream is not what its trailer hashes');
    this.done = trailer;
    if (this.held > 0) throw tampered('the stream went on past its trailer');
    return false;
  }
}
