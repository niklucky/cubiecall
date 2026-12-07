import assert from 'node:assert/strict';
import test from 'node:test';
import { arrange, grid, GRID_MAX, pinKey } from '../src/layout.ts';

const tile = (id: string, more: Partial<{ isScreen: boolean; isLocal: boolean }> = {}) =>
  ({ id, identity: id, isScreen: false, isLocal: false, ...more });
const inside = (b: { x: number; y: number; w: number; h: number }, w: number, h: number) =>
  b.x >= -0.01 && b.y >= -0.01 && b.x + b.w <= w + 0.01 && b.y + b.h <= h + 0.01;
const overlap = (a: { x: number; y: number; w: number; h: number }, b: typeof a) =>
  a.x < b.x + b.w - 0.01 && b.x < a.x + a.w - 0.01 && a.y < b.y + b.h - 0.01 && b.y < a.y + a.h - 0.01;

test('four people on a wide stage are two by two, not four tall tiles', () => {
  const boxes = grid(['a', 'b', 'c', 'd'], 0, 0, 1256, 540);
  assert.equal(new Set([...boxes.values()].map((b) => Math.round(b.y))).size, 2);
  for (const b of boxes.values()) assert.ok(b.w >= b.h && b.w / b.h <= 16 / 9 + 1e-9);
});

test('every tile fits the stage and none overlap, in every layout', () => {
  for (const [w, h] of [[1256, 540], [375, 700], [900, 900], [640, 300], [359, 65], [359, 650], [0, 0], [1000, 20], [8, 8], [359, 9], [844, 200]]) {
    for (let n = 1; n <= 12; n++) {
      for (const share of [false, true]) {
        const tiles = Array.from({ length: n }, (_, i) => tile(`t${i}`, { isLocal: i === 0 }));
        if (share) tiles.push(tile('screen', { isScreen: true }));
        const { boxes, more } = arrange(tiles, 't1', w, h, 120);
        const all = [...boxes.values(), ...(more ? [more] : [])];
        for (const b of all) {
          assert.ok(inside(b, w, h) && b.w >= 24 && b.h >= 24, `${n}${share ? '+share' : ''} at ${w}x${h}`);
        }
        for (let i = 0; i < all.length; i++) for (let j = i + 1; j < all.length; j++) assert.ok(!overlap(all[i], all[j]));
        // Whoever isn't on the stage is counted in "+N" (a stage not measured
        // yet, or too small for more than one tile, shows fewer).
        if (w >= 300 && h >= 300) assert.equal(boxes.size + (more?.n ?? 0), tiles.length);
      }
    }
  }
});

test('a share takes the stage; past GRID_MAX the last speaker does', () => {
  const people = Array.from({ length: GRID_MAX + 1 }, (_, i) => tile(`t${i}`, { isLocal: i === 0 }));
  const big = (r: ReturnType<typeof arrange>) =>
    [...r.boxes.entries()].sort(([, a], [, b]) => b.w * b.h - a.w * a.h)[0][0];
  assert.equal(big(arrange([...people, tile('s', { isScreen: true })], '', 1200, 600)), 's');
  assert.equal(big(arrange(people, 't3', 1200, 600)), 't3');
  assert.equal(arrange(people.slice(0, GRID_MAX), 't3', 1200, 600).mode, 'grid');
});

test('a second share is never behind "+N"; a pinned tile takes the stage', () => {
  const tiles = [tile('me', { isLocal: true }), tile('a'), tile('a-share', { isScreen: true }), tile('b'),
    tile('b-share', { isScreen: true }), tile('c'), tile('d'), tile('e')];
  const { boxes } = arrange(tiles, '', 359, 650);
  assert.ok(boxes.has('a-share') && boxes.has('b-share'));
  const pinned = arrange(tiles, '', 1200, 600, 0, pinKey(tiles[4]));
  const big = [...pinned.boxes.entries()].sort(([, x], [, y]) => y.w * y.h - x.w * x.h)[0][0];
  assert.equal(big, 'b-share');
  // A pin that is gone no longer counts.
  assert.equal(arrange(tiles.slice(0, 2), '', 1200, 600, 0, 'b-share').mode, 'grid');
  // A face stays pinned when its camera turns on (its tile id changes).
  const face = arrange([tile('me', { isLocal: true }), { ...tile('cam-sid'), identity: 'a' }, tile('b')], '', 1200, 600, 0, 'face:a');
  assert.equal(face.main, 'cam-sid');
});

test('alone, the invitation is only under the tile when there is room for it', () => {
  const me = [tile('me', { isLocal: true })];
  assert.equal(arrange(me, '', 800, 600, 132).invite, true);
  assert.equal(arrange(me, '', 800, 151, 132).invite, false);
});
