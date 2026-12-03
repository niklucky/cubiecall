// The crop is a square on disk and circular wherever it is shown.
export const CROP = 216;
export const clamp = (value: number, limit: number) => Math.max(-limit, Math.min(limit, value));
export function cropLayout(width: number, height: number, zoom: number, x: number, y: number) {
  const scale = CROP / Math.min(width, height) * zoom;
  const w = width * scale, h = height * scale;
  return { w, h, x: clamp(x, (w - CROP) / 2), y: clamp(y, (h - CROP) / 2) };
}
const invalidImage = () => new Error('This image could not be opened. Try another PNG, JPG or WebP.');
/** Read dimensions without asking the browser to allocate decoded pixels. */
export function imageDimensions(bytes: Uint8Array): { width: number; height: number } {
  const data = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const text = (offset: number, value: string) => {
    for (let i = 0; i < value.length; i++) if (bytes[offset + i] !== value.charCodeAt(i)) return false;
    return true;
  };
  if (bytes.length >= 24 && bytes[0] === 137 && text(1, 'PNG\r\n\x1a\n') && data.getUint32(8) === 13 && text(12, 'IHDR'))
    return { width: data.getUint32(16), height: data.getUint32(20) };
  if (bytes[0] === 0xff && bytes[1] === 0xd8) {
    let offset = 2;
    while (offset < bytes.length) {
      if (bytes[offset++] !== 0xff) throw invalidImage();
      while (bytes[offset] === 0xff) offset++;
      const marker = bytes[offset++];
      if (marker === 0xda || marker === 0xd9) break;
      if (marker === 0x01 || (marker >= 0xd0 && marker <= 0xd8)) continue;
      if (offset + 2 > bytes.length) break;
      const length = data.getUint16(offset);
      if (length < 2 || offset + length > bytes.length) break;
      if (marker >= 0xc0 && marker <= 0xcf && marker !== 0xc4 && marker !== 0xc8 && marker !== 0xcc) {
        if (length < 8) break;
        return { width: data.getUint16(offset + 5), height: data.getUint16(offset + 3) };
      }
      offset += length;
    }
  }
  if (bytes.length >= 20 && text(0, 'RIFF') && text(8, 'WEBP')) {
    const end = data.getUint32(4, true) + 8;
    if (end > bytes.length) throw invalidImage();
    for (let offset = 12; offset + 8 <= end;) {
      const length = data.getUint32(offset + 4, true), start = offset + 8;
      if (start + length > end) break;
      const uint24 = (p: number) => bytes[p] | bytes[p + 1] << 8 | bytes[p + 2] << 16;
      if (text(offset, 'VP8X') && length >= 10)
        return { width: uint24(start + 4) + 1, height: uint24(start + 7) + 1 };
      if (text(offset, 'VP8 ') && length >= 10 && text(start + 3, '\x9d\x01\x2a'))
        return { width: data.getUint16(start + 6, true) & 0x3fff, height: data.getUint16(start + 8, true) & 0x3fff };
      if (text(offset, 'VP8L') && length >= 5 && bytes[start] === 0x2f) {
        const bits = data.getUint32(start + 1, true);
        return { width: (bits & 0x3fff) + 1, height: ((bits >>> 14) & 0x3fff) + 1 };
      }
      offset = start + length + (length % 2);
    }
  }
  throw invalidImage();
}
function checkDimensions({ width, height }: { width: number; height: number }) {
  if (!width || !height) throw invalidImage();
  if (width * height > 24_000_000 || Math.max(width, height) > 8192)
    throw new Error('Choose an image no larger than 24 megapixels and 8192 pixels on either side.');
}
export async function readRoomIcon(file: File): Promise<HTMLCanvasElement> {
  if (!/\.(png|jpe?g|webp)$/i.test(file.name) || !['image/png', 'image/jpeg', 'image/webp', ''].includes(file.type))
    throw new Error('Choose a PNG, JPG or WebP image.');
  if (file.size > 10 * 1024 * 1024) throw new Error('Choose an image smaller than 10 MB.');
  checkDimensions(imageDimensions(new Uint8Array(await file.arrayBuffer())));
  let bitmap: ImageBitmap;
  try { bitmap = await createImageBitmap(file); }
  catch { throw invalidImage(); }
  try {
    checkDimensions(bitmap);
    const scale = Math.min(1, 1024 / Math.max(bitmap.width, bitmap.height));
    const canvas = document.createElement('canvas');
    canvas.width = Math.max(1, Math.round(bitmap.width * scale)); canvas.height = Math.max(1, Math.round(bitmap.height * scale));
    canvas.getContext('2d')!.drawImage(bitmap, 0, 0, canvas.width, canvas.height);
    return canvas;
  } finally { bitmap.close(); }
}
export function croppedIcon(source: HTMLCanvasElement, zoom: number, x: number, y: number): string {
  const view = cropLayout(source.width, source.height, zoom, x, y);
  const result = document.createElement('canvas'); result.width = result.height = 128;
  const context = result.getContext('2d')!;
  context.imageSmoothingQuality = 'high';
  const scale = 128 / CROP;
  context.drawImage(source, (CROP / 2 - view.w / 2 + view.x) * scale,
    (CROP / 2 - view.h / 2 + view.y) * scale, view.w * scale, view.h * scale);
  return result.toDataURL('image/png');
}
