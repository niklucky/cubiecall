import test from 'node:test';
import assert from 'node:assert/strict';
import { CROP, cropLayout, readRoomIcon } from '../src/room-icon.ts';

test('pan limits keep the circular crop covered for portrait and landscape images at every zoom', () => {
  for (const [width, height] of [[640, 480], [480, 640], [1, 200], [200, 1], [128, 128]]) {
    for (const zoom of [1, 1.01, 2, 3]) {
      for (const offset of [-100_000, 0, 100_000]) {
        const v = cropLayout(width, height, zoom, offset, -offset);
        assert.ok(v.w / 2 - Math.abs(v.x) >= CROP / 2 - 1e-8);
        assert.ok(v.h / 2 - Math.abs(v.y) >= CROP / 2 - 1e-8);
      }
    }
  }
});
test('zooming out clamps the existing position before saving', () => {
  const before = cropLayout(600, 400, 3, 500, -500);
  const after = cropLayout(600, 400, 1, before.x, before.y);
  assert.equal(Math.abs(after.y), 0);
  assert.equal(after.x, (after.w - CROP) / 2);
});
test('unsupported and oversized files are rejected before decoding', async () => {
  await assert.rejects(readRoomIcon({ name: 'image.svg', type: 'image/svg+xml', size: 20 } as File), /PNG, JPG or WebP/);
  await assert.rejects(readRoomIcon({ name: 'image.webp', type: 'image/webp', size: 11 * 1024 * 1024 } as File), /10 MB/);
});
