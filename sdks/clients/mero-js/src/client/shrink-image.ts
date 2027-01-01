const DEFAULT_MAX_SIDE = 2048; // longest edge kept, in pixels
const DEFAULT_QUALITY = 0.85; // JPEG quality
const UNTOUCHED = ['image/gif', 'image/svg+xml']; // animation and vectors are lost on a canvas
const RGBA_BYTES = 4; // per pixel; alpha is the last

export interface ShrinkImageOptions {
  /** The longest edge of the result, in pixels (2048). */
  maxSide?: number;
  /** JPEG quality from 0 to 1 (0.85). */
  quality?: number;
}

/**
 * Scales a picked image down and re-encodes it before an upload: PNG when it has transparency, else JPEG.
 * Browser only. Answers `file` itself when the result is not smaller or anything fails, so it never blocks an upload.
 */
export async function shrinkImage(
  file: Blob,
  { maxSide = DEFAULT_MAX_SIDE, quality = DEFAULT_QUALITY }: ShrinkImageOptions = {}
): Promise<Blob> {
  if (!file.type.startsWith('image/') || UNTOUCHED.includes(file.type)) return file;
  try {
    const canvas = await draw(file, maxSide);
    const type = hasTransparency(canvas) ? 'image/png' : 'image/jpeg';
    const out = await encode(canvas, type, quality);
    return out?.type === type && out.size < file.size ? out : file;
  } catch {
    return file;
  }
}

async function draw(file: Blob, maxSide: number): Promise<HTMLCanvasElement | OffscreenCanvas> {
  const bitmap = await createImageBitmap(file, { imageOrientation: 'from-image' });
  try {
    const scale = Math.min(1, maxSide / Math.max(bitmap.width, bitmap.height));
    const width = Math.max(1, Math.round(bitmap.width * scale));
    const height = Math.max(1, Math.round(bitmap.height * scale));
    const canvas =
      typeof OffscreenCanvas === 'undefined'
        ? Object.assign(document.createElement('canvas'), { width, height })
        : new OffscreenCanvas(width, height);
    context(canvas).drawImage(bitmap, 0, 0, width, height);
    return canvas;
  } finally {
    bitmap.close();
  }
}

function context(canvas: HTMLCanvasElement | OffscreenCanvas): CanvasRenderingContext2D {
  return canvas.getContext('2d') as CanvasRenderingContext2D;
}

function hasTransparency(canvas: HTMLCanvasElement | OffscreenCanvas): boolean {
  const { data } = context(canvas).getImageData(0, 0, canvas.width, canvas.height);
  for (let i = RGBA_BYTES - 1; i < data.length; i += RGBA_BYTES) if (data[i] !== 255) return true;
  return false;
}

function encode(canvas: HTMLCanvasElement | OffscreenCanvas, type: string, quality: number): Promise<Blob | null> {
  if ('convertToBlob' in canvas) return canvas.convertToBlob({ type, quality });
  return new Promise((resolve) => canvas.toBlob(resolve, type, quality));
}
