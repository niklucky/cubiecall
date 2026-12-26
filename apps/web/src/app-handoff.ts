// Opening a call link in the Cubie app instead of the browser. A page can't
// tell whether the app is installed: it hands the link over and watches
// whether the browser loses focus, which is what happens when the app comes
// forward. Once that has worked, this browser opens the app by itself for
// the next links, until the person joins in the browser instead.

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
type Shown = Pick<Document, 'addEventListener' | 'removeEventListener' | 'visibilityState'>;

/** Hand `url` to the app. `opened` runs once the page loses focus to it
 *  (the browser may first ask whether to open Cubie, so there's no time
 *  limit); the returned function stops watching. */
export function openApp(url: string, opened: () => void, go: (url: string) => void = u => { location.href = u; },
  win: Watched = window, doc: Shown = document): () => void {
  let done = false;
  const left = () => {
    if (done) return;
    stop();
    opened();
  };
  const hidden = () => { if (doc.visibilityState === 'hidden') left(); };
  const stop = () => {
    done = true;
    win.removeEventListener('blur', left);
    win.removeEventListener('pagehide', left);
    doc.removeEventListener('visibilitychange', hidden);
  };
  win.addEventListener('blur', left);
  win.addEventListener('pagehide', left);
  doc.addEventListener('visibilitychange', hidden);
  go(url);
  return stop;
}
