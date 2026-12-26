// Opening a call link in the Cubie app instead of the browser. A page can't
// tell whether the app is installed: it hands the link over and watches
// whether the page loses focus the way it does when the app comes forward.
// That's a guess (the browser's own "Open Cubie?" can look the same), so it
// only changes what the page says. The browser opens the app by itself for
// the next links only once the person asks for it, until they join in the
// browser instead.

/** The apps that open call links: the Mac's and the iPhone's. Windows and
 *  Android have none yet. */
export type AppPlatform = 'mac' | 'iphone';

export function appPlatform(userAgent: string, touchPoints: number): AppPlatform | null {
  if (/iPhone|iPod/.test(userAgent)) return 'iphone';
  // An iPad says "Macintosh" too, and has a touch screen; the app is for iPhones.
  if (/Macintosh/.test(userAgent) && touchPoints < 2) return 'mac';
  return null;
}

/** The link for the app. `quipcall://` is the scheme both generations of the
 *  app register; an app too old for invitations ignores those. */
export function appLink(target: { roomId: string; invitation: string }): string | null {
  if (target.invitation) return /^[A-Za-z0-9_-]{16,128}$/.test(target.invitation) ? `quipcall://invite/${target.invitation}` : null;
  if (target.roomId) return /^[A-Za-z0-9._-]{1,64}$/.test(target.roomId) ? `quipcall://join/${target.roomId}` : null;
  return null;
}

const MARK = 'cubie.app';
type Marks = Pick<Storage, 'getItem' | 'setItem' | 'removeItem'>;

/** The app opened a link in this browser before, and wasn't turned down since. */
export function prefersApp(storage?: Marks): boolean {
  try { return (storage ?? localStorage).getItem(MARK) === '1'; } catch { return false; }
}
export function rememberApp(yes: boolean, storage?: Marks): void {
  try {
    const marks = storage ?? localStorage;
    if (yes) marks.setItem(MARK, '1'); else marks.removeItem(MARK);
  } catch { /* Then the button is offered every time. */ }
}

type Watched = Pick<Window, 'addEventListener' | 'removeEventListener'>;
type Shown = Pick<Document, 'addEventListener' | 'removeEventListener' | 'visibilityState' | 'hasFocus'>;
type Timers = { set: (f: () => void, ms: number) => unknown; clear: (id: unknown) => void };
const timers: Timers = { set: (f, ms) => setTimeout(f, ms), clear: id => clearTimeout(id as ReturnType<typeof setTimeout>) };

/** How long to wait for the app after a click. The browser may first ask
 *  whether to open Cubie, so it's generous. After it the page stops
 *  listening, so leaving it later for some other reason isn't taken for the
 *  app. */
export const WAIT_MS = 60_000;
/** How long when the page opened the app by itself: the browser was told
 *  before to open Cubie, so it does at once or not at all (it may refuse a
 *  page that does it without a click). */
export const AUTO_WAIT_MS = 5_000;
/** A Mac's page that loses focus, and is still visible and without it after
 *  this, went to another app; one that's hidden by then went to another tab,
 *  and one that has it back was only asked something. */
const SETTLE_MS = 300;

type Handoff = {
  /** Nothing came of it within `wait`. */
  gaveUp?: () => void;
  wait?: number;
  go?: (url: string) => void;
  win?: Watched;
  doc?: Shown;
  clock?: Timers;
};

/** Hand `url` to the app. `opened` runs once the page loses focus to it: on a
 *  Mac the window goes to the back but stays visible; on an iPhone the page
 *  is hidden as the app comes forward. Leaving the page (the download link)
 *  stops listening, as does the wait running out; so does the returned
 *  function. */
export function openApp(url: string, platform: AppPlatform, opened: () => void, {
  gaveUp = () => {}, wait = WAIT_MS, go = u => { location.href = u; },
  win = window, doc = document, clock = timers,
}: Handoff = {}): () => void {
  let done = false;
  let settle: unknown;
  const left = () => {
    if (done) return;
    stop();
    opened();
  };
  const blurred = () => {
    if (platform !== 'mac' || done) return;
    clock.clear(settle);
    settle = clock.set(() => { if (doc.visibilityState === 'visible' && !doc.hasFocus()) left(); }, SETTLE_MS);
  };
  const hidden = () => { if (platform === 'iphone' && doc.visibilityState === 'hidden') left(); };
  const stop = () => {
    done = true;
    clock.clear(settle);
    clock.clear(limit);
    win.removeEventListener('blur', blurred);
    win.removeEventListener('pagehide', stop);
    doc.removeEventListener('visibilitychange', hidden);
  };
  const limit = clock.set(() => { if (!done) { stop(); gaveUp(); } }, wait);
  win.addEventListener('blur', blurred);
  win.addEventListener('pagehide', stop);
  doc.addEventListener('visibilitychange', hidden);
  go(url);
  return stop;
}
