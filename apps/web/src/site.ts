// "/" is both the public home page and the web app (index.html decides which
// before any of this loads). A browser that has signed in is remembered, so
// its next visit to "/" opens Home instead of the page for visitors.
const KEY = 'cubie.signedin';

export function rememberSignedIn(signedIn: boolean, storage: Pick<Storage, 'setItem' | 'removeItem'> = localStorage) {
  try { if (signedIn) storage.setItem(KEY, '1'); else storage.removeItem(KEY); } catch { /* No storage: "/" stays the public page. */ }
}

/** Nobody is signed in and nothing was asked for: the public page. It is in
 *  the same document, so the address is loaded again without the mark that
 *  chose the app. Says whether it did: storage that can't forget would only
 *  bring the app back, and then the sign-in screen stays. */
export function showSite(storage: Pick<Storage, 'getItem' | 'removeItem'> = localStorage, go: (url: string) => void = url => location.replace(url)): boolean {
  try {
    storage.removeItem(KEY);
    if (storage.getItem(KEY) !== null) return false;
  } catch { return false; }
  go('/');
  return true;
}
