// "/" is both the public home page and the web app (index.html decides which
// before any of this loads). A browser that has signed in is remembered, so
// its next visit to "/" opens Home instead of the page for visitors: "1"
// signed in, "0" known not to be. With no mark at all index.html asks the
// server once (a session from before the mark existed).
const KEY = 'cubie.signedin';
type Marks = Pick<Storage, 'getItem' | 'setItem'>;

// `localStorage` itself can throw where site data is blocked, so it is only
// ever reached for inside a `try`.
export function rememberSignedIn(signedIn: boolean, storage?: Marks): void {
  try { (storage ?? localStorage).setItem(KEY, signedIn ? '1' : '0'); } catch { /* No storage: "/" stays the public page. */ }
}

/** Nobody is signed in and nothing was asked for: the public page. It is in
 *  the same document, so the address is loaded again without the mark that
 *  chose the app. Says whether it did: storage that can't forget would only
 *  bring the app back, and then the sign-in screen stays. */
export function showSite(storage?: Marks, go: (url: string) => void = url => location.replace(url)): boolean {
  try {
    const marks = storage ?? localStorage;
    marks.setItem(KEY, '0');
    if (marks.getItem(KEY) !== '0') return false;
  } catch { return false; }
  go('/');
  return true;
}

/** What this browser kept under `key`, or null where it keeps nothing. */
export function kept(key: string): string | null {
  try { return localStorage.getItem(key); } catch { return null; }
}
export function keep(key: string, value: string): void {
  try { localStorage.setItem(key, value); } catch { /* It is asked for again next time. */ }
}
