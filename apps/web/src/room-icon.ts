// The crop is a square on disk and circular wherever it is shown.
export const CROP = 216;
export const clamp = (value: number, limit: number) => Math.max(-limit, Math.min(limit, value));
export function cropLayout(width: number, height: number, zoom: number, x: number, y: number) {
  const scale = CROP / Math.min(width, height) * zoom;
  const w = width * scale, h = height * scale;
  return { w, h, x: clamp(x, (w - CROP) / 2), y: clamp(y, (h - CROP) / 2) };
}
export async function readRoomIcon(file: File): Promise<HTMLCanvasElement> {
  if (!/\.(png|jpe?g|webp)$/i.test(file.name) || !['image/png', 'image/jpeg', 'image/webp', ''].includes(file.type))
    throw new Error('Choose a PNG, JPG or WebP image.');
  if (file.size > 10 * 1024 * 1024) throw new Error('Choose an image smaller than 10 MB.');
  let bitmap: ImageBitmap;
  try { bitmap = await createImageBitmap(file); }
  catch { throw new Error('This image could not be opened. Try another PNG, JPG or WebP.'); }
  try {
    if (bitmap.width * bitmap.height > 24_000_000 || Math.max(bitmap.width, bitmap.height) > 8192)
      throw new Error('Choose an image no larger than 24 megapixels and 8192 pixels on either side.');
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
