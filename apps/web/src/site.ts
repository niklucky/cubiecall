// "/" is both the public home page and the web app (index.html decides which
// before any of this loads). A browser that has signed in is remembered, so
// its next visit to "/" opens Home instead of the page for visitors: "1"
// signed in, "0" known not to be. With no mark at all index.html asks the
// server once (a session from before the mark existed).
const KEY = 'cubie.signedin';
// When a tab last signed in: two sign-ins leave the same "1", and this tells
// them apart.
const SINCE = 'cubie.signedin.at';
type Marks = Pick<Storage, 'getItem' | 'setItem'>;
const state = (marks: Marks) => `${marks.getItem(KEY)} ${marks.getItem(SINCE)}`;

// `localStorage` itself can throw where site data is blocked, so it is only
// ever reached for inside a `try`.
/** The mark and its sign-in as they are now: read before asking the server
 *  who is signed in, and handed back as `since` with the answer. */
export function signedInMark(storage?: Marks): string | null {
  try { return state(storage ?? localStorage); } catch { return null; }
}
/** Whether "/" opens Home in this browser. Storage that can't be written
 *  never says so, and then Home needs another address to be found at. */
export function opensHome(storage?: Marks): boolean {
  try { return (storage ?? localStorage).getItem(KEY) === '1'; } catch { return false; }
}
/** `since` is what `signedInMark` said when the answer being recorded was
 *  asked for. "Nobody is signed in" is old news once another tab has signed
 *  in or out meanwhile, and isn't written over its mark. Leave `since` out
 *  for what this tab did itself (signed in, signed out). */
export function rememberSignedIn(signedIn: boolean, storage?: Marks, since?: string | null): void {
  try {
    const marks = storage ?? localStorage;
    if (!signedIn && since !== undefined && state(marks) !== since) return;
    if (signedIn && since === undefined) marks.setItem(SINCE, String(Date.now()));
    marks.setItem(KEY, signedIn ? '1' : '0');
  } catch { /* No storage: "/" stays the public page. */ }
}

/** Nobody is signed in and nothing was asked for: the public page. It is in
 *  the same document, so the address is loaded again without the mark that
 *  chose the app. Storage that can't forget the mark would only bring the
 *  app back: then the page is asked for by "/#top", which is the site's
 *  whatever the mark says. With `since` (as for `rememberSignedIn`), a mark
 *  another tab changed meanwhile is left alone and the address is loaded
 *  again under it. */
export function showSite(storage?: Marks, go: (url: string) => void = url => location.replace(url), since?: string | null): void {
  let stuck = false;
  try {
    const marks = storage ?? localStorage;
    if (since === undefined || state(marks) === since) {
      try { marks.setItem(KEY, '0'); } catch { /* Read-only: seen below. */ }
      stuck = marks.getItem(KEY) === '1';
    }
  } catch { /* No storage at all: "/" is the public page already. */ }
  go(stuck ? '/#top' : '/');
}

/** What this browser kept under `key`, or null where it keeps nothing. */
export function kept(key: string): string | null {
  try { return localStorage.getItem(key); } catch { return null; }
}
export function keep(key: string, value: string): void {
  try { localStorage.setItem(key, value); } catch { /* It is asked for again next time. */ }
}
