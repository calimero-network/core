/**
 * Checking a file's segments, byte for byte as core's `calimero-sealed` crate
 * (`file.rs`) names them: a file is its content cut into 16 MiB segments, each
 * named by its SHA-256, and the file by the hash of that list. A file is not
 * encrypted on its own: it moves only over the sealed channel
 * (https://calimero-network.github.io/core/protocol/blobs/#files-of-component-apps).
 */

import { sha256 as nobleSha256 } from '@noble/hashes/sha2.js';
import { concat, hex } from '../crypto/internal.js';

/** Bytes of every segment of a file but the last (16 MiB); the last holds 1 to that many, or 0 for an empty file. */
export const SEGMENT_BYTES = 16 * 1024 * 1024;
const SEGMENT_DOMAIN = new TextEncoder().encode('calimero.file.segments.v2\0'); // prefix of a file id's preimage

/** Why an export was refused locally. A node's own refusal stays the transport's typed error. */
export type ExportErrorCode = 'BAD_ANSWER' | 'NOT_THE_FILE' | 'TAMPERED' | 'TOO_LARGE' | 'ABORTED';

/** An export that failed a check here, never one the node refused; messages carry no file content. */
export class ExportError extends Error {
  constructor(
    readonly code: ExportErrorCode,
    message: string,
  ) {
    super(message);
    this.name = 'ExportError';
  }
}

const sha256 = async (data: Uint8Array): Promise<Uint8Array> =>
  new Uint8Array(await crypto.subtle.digest('SHA-256', data));

/** The file id: SHA-256 over the domain, the segment count (u32 big-endian) and the ordered segment hashes. */
export function fileId(segments: Uint8Array[]): Promise<Uint8Array> {
  const count = new Uint8Array(4);
  new DataView(count.buffer).setUint32(0, segments.length, false);
  return sha256(concat(SEGMENT_DOMAIN, count, ...segments));
}

/**
 * Joins a file's segments in order, each checked against the list (and its
 * length) before any of it is handed on, then the whole against the content's
 * size and SHA-256. Output is authentic but may be a prefix of the file until
 * {@link finishExpecting} returns.
 */
export class SegmentReader {
  private next = 0;
  private size = 0;
  private readonly hash = nobleSha256.create();
  private readonly segments: string[];

  constructor(segments: Uint8Array[]) {
    this.segments = segments.map(hex);
  }

  /** Take the next segment; returns its bytes once they check out. */
  async push(segment: Uint8Array): Promise<Uint8Array> {
    const want = this.segments[this.next];
    if (want === undefined) throw new ExportError('TAMPERED', `the file has no segment ${this.next}`);
    const last = this.next + 1 === this.segments.length;
    if (last ? segment.length > SEGMENT_BYTES || (segment.length === 0 && this.next > 0) : segment.length !== SEGMENT_BYTES) {
      throw new ExportError('TAMPERED', `segment ${this.next} is not the length a segment there has`);
    }
    if (hex(await sha256(segment)) !== want) {
      throw new ExportError('TAMPERED', `segment ${this.next} is not the one the file lists`);
    }
    this.next += 1;
    this.hash.update(segment);
    this.size += segment.length;
    return segment;
  }

  /** Check the whole content's size and SHA-256; refuses a missing segment. */
  finishExpecting(size: number, sha256Hex: string): void {
    if (this.next !== this.segments.length) throw new ExportError('TAMPERED', 'the file is missing segments');
    if (this.size !== size || hex(this.hash.digest()) !== sha256Hex) {
      throw new ExportError('TAMPERED', 'the file is not the size and hash it was recorded with');
    }
  }
}
