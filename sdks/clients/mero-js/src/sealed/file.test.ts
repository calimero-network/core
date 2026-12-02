import { describe, expect, it } from 'vitest';

import { concat, hex } from '../crypto/internal.js';
import { SEGMENT_BYTES, SegmentReader, fileId } from './file.js';

const sha = async (data: Uint8Array) => new Uint8Array(await crypto.subtle.digest('SHA-256', data));
const filled = (len: number, byte: number) => new Uint8Array(len).fill(byte);

describe('fileId', () => {
  it('matches the Rust known answer: SHA-256(domain || u32 BE count || hashes)', async () => {
    // core's crates/sealed/src/file.rs `the_id_matches_its_known_answer`, over [[1; 32], [2; 32]]
    expect(hex(await fileId([filled(32, 1), filled(32, 2)]))).toBe(
      '8605aa3dd12dc35441095cde7cb283a339f1899894de0b0698454e0d3bdb4920',
    );
  });

  it('changes with any change of the list', async () => {
    const [a, b, c] = [filled(32, 1), filled(32, 2), filled(32, 3)];
    const id = hex(await fileId([a, b, c]));
    expect(hex(await fileId([a, b]))).not.toBe(id);
    expect(hex(await fileId([b, a, c]))).not.toBe(id);
    expect(hex(await fileId([a, b, c, c]))).not.toBe(id);
  });

  it('has the 16 MiB segment size', () => expect(SEGMENT_BYTES).toBe(16 * 1024 * 1024));
});

describe('SegmentReader', () => {
  it('passes segments that check out and proves the whole', async () => {
    const one = filled(SEGMENT_BYTES, 7);
    const two = filled(5, 8);
    const reader = new SegmentReader([await sha(one), await sha(two)]);
    expect(await reader.push(one)).toBe(one);
    expect(await reader.push(two)).toBe(two);
    reader.finishExpecting(SEGMENT_BYTES + 5, hex(await sha(concat(one, two))));
  });

  it('takes the one empty segment of an empty file', async () => {
    const empty = new Uint8Array();
    const reader = new SegmentReader([await sha(empty)]);
    await reader.push(empty);
    reader.finishExpecting(0, hex(await sha(empty)));
  });

  it('refuses a segment whose bytes are not its hash', async () => {
    const reader = new SegmentReader([await sha(filled(5, 1))]);
    await expect(reader.push(filled(5, 2))).rejects.toThrow('is not the one the file lists');
  });

  it('refuses a short segment before the last, even one that matches its hash', async () => {
    const short = filled(10, 1);
    const reader = new SegmentReader([await sha(short), await sha(short)]);
    await expect(reader.push(short)).rejects.toThrow('not the length');
  });

  it('refuses an empty last segment after others', async () => {
    const full = filled(SEGMENT_BYTES, 1);
    const empty = new Uint8Array();
    const reader = new SegmentReader([await sha(full), await sha(empty)]);
    await reader.push(full);
    await expect(reader.push(empty)).rejects.toThrow('not the length');
  });

  it('refuses a segment past the list, a missing one, and a wrong size or hash', async () => {
    const data = filled(5, 1);
    const reader = new SegmentReader([await sha(data)]);
    await reader.push(data);
    await expect(reader.push(data)).rejects.toThrow('has no segment 1');
    expect(() => reader.finishExpecting(6, hex(new Uint8Array(32)))).toThrow('size and hash');

    const twice = new SegmentReader([await sha(data), await sha(data)]);
    expect(() => twice.finishExpecting(0, hex(new Uint8Array(32)))).toThrow('missing segments');

    const wrongHash = new SegmentReader([await sha(data)]);
    await wrongHash.push(data);
    expect(() => wrongHash.finishExpecting(5, '00'.repeat(32))).toThrow('size and hash');
  });
});
