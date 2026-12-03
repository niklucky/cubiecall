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

test('oversized PNG, JPEG and WebP headers are rejected without decoding pixels', async () => {
  const { imageDimensions } = await import('../src/room-icon.ts');
  const png = new Uint8Array(24);
  png.set([137,80,78,71,13,10,26,10,0,0,0,13,73,72,68,82]);
  new DataView(png.buffer).setUint32(16, 50_000); new DataView(png.buffer).setUint32(20, 50_000);
  const jpeg = new Uint8Array([0xff,0xd8,0xff,0xe1,0,4,0,0,0xff,0xc2,0,8,8,0x27,0x10,0x27,0x10,3]);
  const webp = new Uint8Array(30);
  webp.set(new TextEncoder().encode('RIFF')); new DataView(webp.buffer).setUint32(4, 22, true);
  webp.set(new TextEncoder().encode('WEBPVP8X'), 8); new DataView(webp.buffer).setUint32(16, 10, true);
  webp.set([0x0f,0x27,0,0x0f,0x27,0],24);
  assert.deepEqual(imageDimensions(png), { width: 50_000, height: 50_000 });
  assert.deepEqual(imageDimensions(jpeg), { width: 10_000, height: 10_000 });
  assert.deepEqual(imageDimensions(webp), { width: 10_000, height: 10_000 });
  let decodes = 0;
  const original = globalThis.createImageBitmap;
  globalThis.createImageBitmap = (async () => { decodes++; throw new Error('must not decode'); }) as typeof createImageBitmap;
  try {
    for (const [bytes, name, type] of [[png, 'image.png', 'image/png'], [jpeg, 'image.jpg', 'image/jpeg'], [webp, 'image.webp', 'image/webp']] as const)
      await assert.rejects(readRoomIcon(new File([bytes], name, { type })), /24 megapixels/);
    await assert.rejects(readRoomIcon(new File([new Uint8Array(20)], 'bad.png', { type: 'image/png' })), /could not be opened/);
    assert.equal(decodes, 0);
  } finally { globalThis.createImageBitmap = original; }
});

test('name-only settings preserve newer icons and use the persisted room', async () => {
  const { updateRoomSettings } = await import('../src/api.ts');
  const original = globalThis.fetch;
  const bodies: unknown[] = [];
  const persisted = { id: 'room', name: 'Renamed', icon: 'newer image', kind: 'private', owner: 'owner' };
  globalThis.fetch = async (_url, init) => {
    assert.equal(init?.method, 'PATCH');
    bodies.push(JSON.parse(init?.body as string));
    return new Response(JSON.stringify(persisted), { status: 200 });
  };
  try {
    assert.deepEqual((await updateRoomSettings('room', 'Renamed')).room, persisted);
    await updateRoomSettings('room', 'Renamed', null);
    await updateRoomSettings('room', 'Renamed', 'chosen image');
    assert.deepEqual(bodies, [{ name: 'Renamed' }, { name: 'Renamed', icon: null }, { name: 'Renamed', icon: 'chosen image' }]);
  } finally { globalThis.fetch = original; }
});

test('dimension preflight accepts the three WebP encodings and JPEG metadata before the frame', async () => {
  const { imageDimensions } = await import('../src/room-icon.ts');
  const riff = (tag: string, payload: Uint8Array) => {
    const bytes = new Uint8Array(20 + payload.length + payload.length % 2), view = new DataView(bytes.buffer);
    bytes.set(new TextEncoder().encode('RIFF')); view.setUint32(4, bytes.length - 8, true);
    bytes.set(new TextEncoder().encode(`WEBP${tag}`), 8); view.setUint32(16, payload.length, true); bytes.set(payload, 20);
    return bytes;
  };
  const extended = new Uint8Array(10); extended.set([0x8f,1,0,0x2b,1,0],4);
  const lossy = new Uint8Array(10); lossy.set([0x9d,1,0x2a],3);
  new DataView(lossy.buffer).setUint16(6,400,true); new DataView(lossy.buffer).setUint16(8,300,true);
  const lossless = new Uint8Array(5); lossless[0] = 0x2f;
  new DataView(lossless.buffer).setUint32(1,399 | 299 << 14,true);
  for (const [tag, payload] of [['VP8X',extended],['VP8 ',lossy],['VP8L',lossless]] as const)
    assert.deepEqual(imageDimensions(riff(tag,payload)), { width:400,height:300 });
  const jpeg = new Uint8Array([0xff,0xd8,0xff,0xe1,0,4,0,0,0xff,0xff,0xc0,0,8,8,1,44,1,144,3]);
  assert.deepEqual(imageDimensions(jpeg),{width:400,height:300});
  for (const data of [new Uint8Array(), new Uint8Array([0xff,0xd8,0xff,0xe1,0xff,0xff]), riff('VP8X',new Uint8Array(2))])
    assert.throws(() => imageDimensions(data), /could not be opened/);
});

test('legacy settings replies preserve renames and report unsupported icons', async () => {
  const { updateRoomSettings } = await import('../src/api.ts');
  const original = globalThis.fetch;
  const persisted = { id:'room',name:'Server name',kind:'private',owner:'owner' };
  const methods: string[] = [];
  globalThis.fetch = async (_url, init) => {
    const method=init?.method ?? 'GET'; methods.push(method);
    return new Response(JSON.stringify(method === 'PATCH' ? { ok:true } : { room:persisted }));
  };
  try {
    assert.deepEqual((await updateRoomSettings('room','Renamed')).room,persisted);
    const partial = await updateRoomSettings('room','Renamed','chosen');
    assert.deepEqual(partial.room,persisted);
    assert.match(partial.warning!,/name was saved. Update your Cubie server/);
    assert.deepEqual(methods,['PATCH','GET','PATCH','GET']);
  } finally { globalThis.fetch = original; }
});
