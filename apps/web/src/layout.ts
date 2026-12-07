/** Where each tile of the call goes on the stage, in pixels.
 *
 * Every tile stays in one keyed list and is only moved and resized, so a
 * change of layout never detaches a video. A tile that doesn't fit is hidden:
 * with adaptiveStream on, LiveKit then stops receiving its video. */

export interface Box { x: number; y: number; w: number; h: number }
export interface Arranged {
  mode: 'alone' | 'grid' | 'focus';
  boxes: Map<string, Box>;
  /** The big tile, in focus. */
  main?: string;
  /** Alone, with room under the tile for the invitation. */
  invite?: boolean;
  /** "+N" in place of the strip's last tile, for those that don't fit. */
  more: (Box & { n: number }) | null;
}
export interface Placeable { id: string; isScreen: boolean; isLocal: boolean; identity: string }

/** What a pin holds on to: a share by its track, a face by its person, as a
 *  face tile's id changes when a camera turns on or off. */
export const pinKey = (t: Placeable) => (t.isScreen ? t.id : `face:${t.identity}`);
/** Smaller than this, a tile isn't worth showing. */
const SMALLEST = 24;

export const GAP = 8;
/** Up to this many people share the stage evenly; more, and the one
 *  speaking gets it, with the others in a strip. */
export const GRID_MAX = 6;
const WIDEST = 16 / 9;

/** Tiles as big as they can be: the column count that gives the largest tile,
 *  rows centred. Tiles are 16:9 at the widest, and no taller than square on a
 *  wide stage (3:4 on a tall one), where cameras would lose too much. */
export function grid(ids: string[], x0: number, y0: number, w: number, h: number): Map<string, Box> {
  const n = ids.length;
  const boxes = new Map<string, Box>();
  if (n === 0 || w <= 0 || h <= 0) return boxes;
  const tallest = w >= h ? 1 : 3 / 4;
  let best = { cols: 1, rows: n, tw: 0, th: 0 };
  for (let cols = 1; cols <= n; cols++) {
    const rows = Math.ceil(n / cols);
    let tw = (w - GAP * (cols - 1)) / cols;
    let th = (h - GAP * (rows - 1)) / rows;
    if (tw <= 0 || th <= 0) continue;
    if (tw / th > WIDEST) tw = th * WIDEST;
    else if (tw / th < tallest) th = tw / tallest;
    if (tw * th > best.tw * best.th) best = { cols, rows, tw, th };
  }
  const { cols, rows, tw, th } = best;
  if (tw < SMALLEST || th < SMALLEST) return boxes;
  const top = y0 + (h - (rows * th + GAP * (rows - 1))) / 2;
  ids.forEach((id, i) => {
    const row = Math.floor(i / cols);
    const inRow = Math.min(cols, n - row * cols);
    const left = x0 + (w - (inRow * tw + GAP * (inRow - 1))) / 2;
    boxes.set(id, { x: left + (i % cols) * (tw + GAP), y: top + row * (th + GAP), w: tw, h: th });
  });
  return boxes;
}

/** One tile big, the rest in a strip: on the right of a wide stage, under a
 *  narrow one. */
function focus(main: string, rest: string[], w: number, h: number): Omit<Arranged, 'mode'> {
  const boxes = new Map<string, Box>();
  let more: Arranged['more'] = null;
  // With no room for the others, the big tile alone (People lists everyone).
  const alone = () => {
    boxes.clear();
    boxes.set(main, { x: 0, y: 0, w, h });
    return { boxes, more: null };
  };
  if (rest.length === 0) return alone();
  const side = w >= 640 && w > h;
  if (!side && h > w * 1.2) {
    // A phone held upright: the big tile as wide as the stage and no taller
    // than it needs, the others in a grid under it (up to four, then "+N").
    const mh = Math.min(h * 0.6, Math.max(w * 0.75, h - 2 * w));
    boxes.set(main, { x: 0, y: 0, w, h: mh });
    const shown = rest.length > 4 ? rest.slice(0, 3) : rest;
    const ids = rest.length > 4 ? [...shown, '+'] : shown;
    const placed = grid(ids, 0, mh + GAP, w, h - mh - GAP);
    for (const id of shown) {
      const box = placed.get(id);
      if (box) boxes.set(id, box);
    }
    if (placed.size === 0) return alone();
    const plus = placed.get('+');
    if (plus) more = { ...plus, n: rest.length - shown.length };
    return { boxes, more };
  }
  // Strip tiles are 4:3, a sixth of the stage across (or down), within
  // reason, and never more than 40% of a short stage: the big tile comes first.
  let tw = side ? clamp(w * 0.17, 128, 232) : clamp(h * 0.2, 76, 124) * (4 / 3);
  tw = Math.max(0, Math.min(tw, side ? Math.min(w * 0.4, (h * 4) / 3) : Math.min(w, (h * 0.4 * 4) / 3)));
  const th = tw * 0.75;
  if (th < SMALLEST || (side ? w - tw - GAP : h - th - GAP) < SMALLEST * 2) return alone();
  const room = side ? h : w;
  const step = side ? th + GAP : tw + GAP;
  const fits = Math.max(1, Math.floor((room + GAP) / step));
  const shown = rest.length > fits ? fits - 1 : rest.length;
  const count = rest.length > fits ? fits : rest.length;
  const span = count * step - GAP;
  const start = (room - span) / 2;
  const at = (i: number): Box => side
    ? { x: w - tw, y: start + i * step, w: tw, h: th }
    : { x: start + i * step, y: h - th, w: tw, h: th };
  rest.slice(0, shown).forEach((id, i) => boxes.set(id, at(i)));
  if (shown < rest.length) more = { ...at(shown), n: rest.length - shown };
  boxes.set(main, side ? { x: 0, y: 0, w: w - tw - GAP, h } : { x: 0, y: 0, w, h: h - th - GAP });
  return { boxes, more };
}

/** Alone: your tile, smaller, over the invitation. Everyone sharing the
 *  stage up to GRID_MAX. A screen, or past that whoever spoke last, big;
 *  `pinned` (a tile clicked in the strip) goes before both. */
export function arrange(tiles: Placeable[], lastSpeaker: string, w: number, h: number, footer = 0, pinned = ''): Arranged {
  // Not measured yet, or too small for a tile: nothing on the stage.
  if (!(w >= SMALLEST && h >= SMALLEST)) return { mode: 'grid', boxes: new Map(), more: null };
  const screens = tiles.filter((t) => t.isScreen);
  const pin = tiles.length > 1 && pinned ? tiles.find((t) => pinKey(t) === pinned) : undefined;
  if (pin || screens.length > 0 || tiles.length > GRID_MAX) {
    // Someone else's share before your own: you know what's on your screen.
    const main = pin
      ?? screens.find((t) => !t.isLocal) ?? screens[0]
      ?? tiles.find((t) => !t.isLocal && t.identity === lastSpeaker) ?? tiles.find((t) => !t.isLocal) ?? tiles[0];
    // Other shares first in the strip, so none ends up behind "+N".
    const rest = tiles.filter((t) => t !== main).sort((a, b) => Number(b.isScreen) - Number(a.isScreen));
    return { mode: 'focus', main: main.id, ...focus(main.id, rest.map((t) => t.id), w, h) };
  }
  if (tiles.length === 1) {
    // 4:3, up to 560 wide, centred over the invitation (on a stage too
    // short for both, the tile alone).
    const invite = h - footer >= SMALLEST * 2;
    const space = invite ? h - footer : h;
    const tw = Math.min(w, 560, (space * 4) / 3);
    const th = (tw * 3) / 4;
    if (th < SMALLEST) return { mode: 'grid', boxes: new Map(), more: null };
    const box = { x: (w - tw) / 2, y: (space - th) / 2, w: tw, h: th };
    return { mode: 'alone', boxes: new Map([[tiles[0].id, box]]), more: null, invite };
  }
  return { mode: 'grid', boxes: grid(tiles.map((t) => t.id), 0, 0, w, h), more: null };
}

const clamp = (v: number, lo: number, hi: number) => Math.min(hi, Math.max(lo, v));
