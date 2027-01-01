import { afterEach, describe, expect, it, vi } from 'vitest';

import { shrinkImage } from './shrink-image.js';

const blob = (size: number, type: string): Blob => new Blob([new Uint8Array(size)], { type });

/** A browser whose encoder answers `out`, for a picture of `width` x `height` with one pixel of `alpha`. */
function browser(out: Blob | null, { width = 4000, height = 2000, alpha = 255, offscreen = true } = {}) {
  const seen = { size: [] as number[], encoded: [] as unknown[], closed: 0, options: undefined as unknown };
  const context = { drawImage: vi.fn(), getImageData: () => ({ data: [1, 2, 3, 255, 4, 5, 6, alpha] }) };
  vi.stubGlobal('createImageBitmap', async (_file: Blob, options: unknown) => {
    seen.options = options;
    return { width, height, close: () => seen.closed++ };
  });
  class Offscreen {
    constructor(public width: number, public height: number) {
      seen.size = [width, height];
    }
    getContext = () => context;
    convertToBlob = async ({ type, quality }: { type: string; quality: number }) => {
      seen.encoded = [type, quality];
      return out;
    };
  }
  vi.stubGlobal('OffscreenCanvas', offscreen ? Offscreen : undefined);
  vi.stubGlobal('document', {
    createElement: () => ({
      getContext: () => context,
      toBlob: (done: (b: Blob | null) => void, type: string, quality: number) => {
        seen.encoded = [type, quality];
        done(out);
      },
    }),
  });
  return seen;
}

describe('shrinkImage', () => {
  afterEach(() => vi.unstubAllGlobals());

  it('scales an opaque photo down, turned upright, to a smaller JPEG', async () => {
    const out = blob(100, 'image/jpeg');
    const seen = browser(out);
    expect(await shrinkImage(blob(1000, 'image/png'))).toBe(out);
    expect(seen).toEqual({
      size: [2048, 1024],
      encoded: ['image/jpeg', 0.85],
      closed: 1,
      options: { imageOrientation: 'from-image' },
    });
  });

  it('takes maxSide and quality, and never scales up', async () => {
    const seen = browser(blob(100, 'image/jpeg'));
    await shrinkImage(blob(1000, 'image/jpeg'), { maxSide: 512, quality: 0.7 });
    expect(seen.size).toEqual([512, 256]);
    expect(seen.encoded).toEqual(['image/jpeg', 0.7]);
    await shrinkImage(blob(1000, 'image/jpeg'), { maxSide: 9000 });
    expect(seen.size).toEqual([4000, 2000]);
  });

  it('keeps PNG for a picture with transparency', async () => {
    const out = blob(100, 'image/png');
    browser(out, { alpha: 0 });
    expect(await shrinkImage(blob(1000, 'image/png'))).toBe(out);
  });

  it('draws on a page canvas where there is no OffscreenCanvas', async () => {
    const out = blob(100, 'image/jpeg');
    const seen = browser(out, { offscreen: false });
    expect(await shrinkImage(blob(1000, 'image/jpeg'))).toBe(out);
    expect(seen.encoded).toEqual(['image/jpeg', 0.85]);
  });

  it.each([
    ['is not smaller', blob(1000, 'image/jpeg')],
    ['has another type than asked for', blob(10, 'image/png')],
    ['is missing', null],
  ])('answers the original when the result %s', async (_why, out) => {
    browser(out);
    const file = blob(1000, 'image/jpeg');
    expect(await shrinkImage(file)).toBe(file);
  });

  it('answers the original outside a browser or when it cannot be decoded', async () => {
    const file = blob(1000, 'image/heic');
    expect(await shrinkImage(file)).toBe(file);
  });

  it.each(['image/gif', 'image/svg+xml', 'application/pdf', ''])('leaves %j alone', async (type) => {
    browser(blob(1, 'image/jpeg'));
    const file = blob(1000, type);
    expect(await shrinkImage(file)).toBe(file);
  });
});
