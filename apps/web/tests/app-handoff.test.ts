import test from 'node:test';
import assert from 'node:assert/strict';
import { WAIT_MS, appLink, appPlatform, openApp, prefersApp, rememberApp } from '../src/app-handoff.ts';

const mac = 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36';
const iphone = 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1';
const windows = 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36';
const android = 'Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Mobile Safari/537.36';

test('only Macs and iPhones have an app to open', () => {
  assert.equal(appPlatform(mac, 0), 'mac');
  assert.equal(appPlatform(iphone, 5), 'iphone');
  // An iPad says it's a Mac, with a touch screen.
  assert.equal(appPlatform(mac, 5), null);
  assert.equal(appPlatform(windows, 0), null);
  assert.equal(appPlatform(android, 5), null);
});

test('the app gets the room or the invitation', () => {
  const token = '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef';
  assert.equal(appLink({ roomId: 'a1b2', invitation: '' }), 'quipcall://join/a1b2');
  assert.equal(appLink({ roomId: '', invitation: token }), `quipcall://invite/${token}`);
  assert.equal(appLink({ roomId: 'a1b2', invitation: token }), `quipcall://invite/${token}`);
  assert.equal(appLink({ roomId: '', invitation: '' }), null);
  assert.equal(appLink({ roomId: 'a b', invitation: '' }), null);
  assert.equal(appLink({ roomId: '', invitation: 'short' }), null);
});

function memory() {
  const items = new Map<string, string>();
  return {
    getItem: (k: string) => items.get(k) ?? null,
    setItem: (k: string, v: string) => { items.set(k, v); },
    removeItem: (k: string) => { items.delete(k); },
  };
}

test('the browser remembers the app until the browser is chosen', () => {
  const marks = memory();
  assert.equal(prefersApp(marks), false);
  rememberApp(true, marks);
  assert.equal(prefersApp(marks), true);
  rememberApp(false, marks);
  assert.equal(prefersApp(marks), false);
  const broken = { getItem: () => { throw new Error('blocked'); }, setItem: () => { throw new Error('blocked'); }, removeItem: () => { throw new Error('blocked'); } };
  rememberApp(true, broken);
  assert.equal(prefersApp(broken), false);
});

function target() {
  const listeners = new Map<string, Set<() => void>>();
  return {
    visibilityState: 'visible' as DocumentVisibilityState,
    focused: false,
    hasFocus() { return this.focused; },
    addEventListener: (type: string, f: () => void) => { if (!listeners.has(type)) listeners.set(type, new Set()); listeners.get(type)!.add(f); },
    removeEventListener: (type: string, f: () => void) => { listeners.get(type)?.delete(f); },
    fire(type: string) { for (const f of [...(listeners.get(type) ?? [])]) f(); },
    count: () => [...listeners.values()].reduce((n, s) => n + s.size, 0),
  };
}

function clock() {
  let now = 0, next = 0;
  const due = new Map<number, { at: number; f: () => void }>();
  return {
    set: (f: () => void, ms: number) => { due.set(++next, { at: now + ms, f }); return next; },
    clear: (id: unknown) => { due.delete(id as number); },
    pending: () => due.size,
    tick(ms: number) {
      now += ms;
      for (const [id, t] of [...due].sort((a, b) => a[1].at - b[1].at)) {
        if (t.at <= now && due.delete(id)) t.f();
      }
    },
  };
}

test('a Mac took the link when the page went to the back but stayed visible, once', () => {
  const win = target(), doc = target(), time = clock();
  const went: string[] = [];
  let opened = 0;
  openApp('quipcall://join/a1', 'mac', () => { opened++; }, { go: url => { went.push(url); }, win: win as never, doc: doc as never, clock: time });
  assert.deepEqual(went, ['quipcall://join/a1']);
  win.fire('blur');
  time.tick(100);
  assert.equal(opened, 0, 'not settled yet');
  win.fire('blur');
  time.tick(400);
  assert.equal(opened, 1);
  win.fire('blur');
  time.tick(400);
  assert.equal(opened, 1);
  assert.equal(win.count() + doc.count() + time.pending(), 0);
});

test('a Mac page that has focus back was not left for the app', () => {
  const win = target(), doc = target(), time = clock();
  let opened = 0, gaveUp = 0;
  openApp('quipcall://join/a1', 'mac', () => { opened++; }, { gaveUp: () => { gaveUp++; }, wait: 5000, go: () => {}, win: win as never, doc: doc as never, clock: time });
  win.fire('blur');
  doc.focused = true;
  time.tick(400);
  assert.equal(opened, 0);
  time.tick(5000);
  assert.equal(gaveUp, 1);
});

test('another tab on a Mac is not the app', () => {
  const win = target(), doc = target(), time = clock();
  let opened = 0;
  openApp('quipcall://join/a1', 'mac', () => { opened++; }, { go: () => {}, win: win as never, doc: doc as never, clock: time });
  win.fire('blur');
  doc.visibilityState = 'hidden';
  doc.fire('visibilitychange');
  time.tick(400);
  assert.equal(opened, 0);
});

test('an iPhone took the link when the page was hidden', () => {
  const win = target(), doc = target(), time = clock();
  let opened = 0;
  openApp('quipcall://join/a1', 'iphone', () => { opened++; }, { go: () => {}, win: win as never, doc: doc as never, clock: time });
  win.fire('blur');
  doc.fire('visibilitychange');
  time.tick(400);
  assert.equal(opened, 0, 'still visible');
  doc.visibilityState = 'hidden';
  doc.fire('visibilitychange');
  assert.equal(opened, 1);
  assert.equal(win.count() + doc.count() + time.pending(), 0);
});

test('leaving the page, waiting too long or choosing the browser stops listening', () => {
  for (const end of ['pagehide', 'wait', 'stop'] as const) {
    const win = target(), doc = target(), time = clock();
    let opened = 0, gaveUp = 0;
    const stop = openApp('quipcall://join/a1', 'mac', () => { opened++; }, { gaveUp: () => { gaveUp++; }, go: () => {}, win: win as never, doc: doc as never, clock: time });
    if (end === 'pagehide') win.fire('pagehide');
    else if (end === 'wait') time.tick(WAIT_MS);
    else stop();
    win.fire('blur');
    time.tick(400);
    assert.equal(opened, 0, end);
    assert.equal(gaveUp, end === 'wait' ? 1 : 0, end);
    assert.equal(win.count() + doc.count() + time.pending(), 0, end);
  }
});
