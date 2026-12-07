import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { runInNewContext } from 'node:vm';
import { curl, day, destination, docPage, docsIndex, downloadTemplate, fill, frontMatter, loadDocs, loadReleases, markdown, pages, partials, plain, releasesPage, slug } from '../site/build.ts';
import { keep, kept, opensHome, rememberSignedIn, showSite, signedInMark } from '../src/site.ts';

const index = readFileSync(new URL('../index.html', import.meta.url), 'utf8');
const boot = index.match(/<script>([\s\S]*?)<\/script>/)![1];

type Visit = { signedIn?: boolean; mark?: string | null; kept?: object; storage?: boolean; me?: { status: number; body?: object; hold?: boolean } };
/** What index.html's first script makes of an address. `to` then moves the
 *  same page to another address without loading it, as a pasted fragment does. */
function mode(address: string, { signedIn = false, mark = signedIn ? '1' : '0', kept = undefined, storage = true, me = undefined }: Visit = {}) {
  const url = new URL(address, 'https://cubie.example');
  const written: string[] = [];
  const attributes: Record<string, string> = {};
  const listeners: Record<string, (event: { persisted?: boolean }) => void> = {};
  const marks = new Map<string, string>(mark === null ? [] : [['cubie.signedin', mark]]);
  const out = { went: '', reloads: 0, asked: [] as string[], settled: Promise.resolve() as Promise<unknown>, release: () => {} };
  const location = { pathname: url.pathname, search: url.search, hash: url.hash, replace: (to: string) => { out.went = to; }, reload: () => { out.reloads += 1; } };
  const document = { title: 'Site', write: (html: string) => written.push(html), documentElement: { setAttribute: (name: string, value: string) => { attributes[name] = value; } } };
  const blocked = () => { throw new Error('no storage'); };
  const localStorage = storage ? { getItem: (key: string) => marks.get(key) ?? null, setItem: (key: string, value: string) => void marks.set(key, value) } : { getItem: blocked, setItem: blocked };
  const fetch = (path: string, _init: object) => {
    out.asked.push(path);
    const held = new Promise<void>(release => { out.release = release; });
    const answer = me ? (me.hold ? held : Promise.resolve()).then(() => ({ ok: me.status === 200, status: me.status, json: async () => me.body })) : Promise.reject(new Error('offline'));
    return { then: (...args: Parameters<Promise<unknown>['then']>) => { const next = answer.then(...args); out.settled = next.catch(() => {}); return next; } };
  };
  runInNewContext(boot, { URLSearchParams, document, location, history: { state: kept ? { cubie: kept } : null }, localStorage, fetch, addEventListener: (name: string, listener: () => void) => { listeners[name] = listener; } });
  return {
    get mode() { return attributes['data-mode']; }, get title() { return document.title; }, get styles() { return written.join(''); },
    get went() { return out.went; }, get reloads() { return out.reloads; }, get asked() { return out.asked; }, get mark() { return marks.get('cubie.signedin') ?? null; },
    settled: async () => { await out.settled; await new Promise(done => setImmediate(done)); },
    to(next: string) { const there = new URL(next, 'https://cubie.example'); Object.assign(location, { pathname: there.pathname, search: there.search, hash: there.hash }); listeners.hashchange?.({}); },
    back() { listeners.pageshow?.({ persisted: true }); },
    sign(value: string) { marks.set('cubie.signedin', value); },
    answer() { out.release(); },
  };
}

test('a visitor gets the public page and nothing of the app', () => {
  const visit = mode('/');
  assert.equal(visit.mode, 'site');
  assert.match(visit.styles, /home\.css/);
  assert.equal(mode('/#features').mode, 'site');
  assert.equal(mode('/', { storage: false }).mode, 'site');
});

test('links into Cubie open the app, whoever opens them', () => {
  for (const address of ['/?room=abc', '/?desktop=challenge&device=phone', '/?manage=abc', '/signin', '/signin#magic=token',
    '/#roomInvite=token', '/#accountInvite=token', '/#magic=old', '/?%72oom=abc', '/#%72oomInvite=token', '/?utm=1&room=abc', '/#x=1&magic=old']) {
    const opened = mode(address);
    assert.equal(opened.mode, 'app', address);
    assert.equal(opened.title, 'Cubie');
    assert.equal(opened.styles, '');
  }
  // A reload after the token has moved out of the address.
  assert.equal(mode('/', { kept: { magic: '', accountInvite: '', roomInvite: 'token' } }).mode, 'app');
  assert.equal(mode('/', { kept: { magic: '', accountInvite: '', roomInvite: '' } }).mode, 'site');
  // A name that only looks like one of the app's, or one with nothing in it, asks for nothing.
  for (const address of ['/?showroom=abc', '/?room=', '/#notmagic=1', '/?x=room=abc']) assert.equal(mode(address).mode, 'site', address);
});

test('a written page answered with the home document asks for its file', () => {
  // nginx without the folder rule: "/docs/" falls back to this document.
  for (const [address, file] of [['/docs/', '/docs/index.html'], ['/docs', '/docs/index.html'], ['/docs/install/', '/docs/install/index.html'],
    ['/docs/install', '/docs/install/index.html'], ['/docs/install/#windows', '/docs/install/index.html#windows'], ['/releases/#v0.6.0', '/releases/index.html#v0.6.0'],
    ['/docs/no-such-page/index.html', '/docs/index.html'], ['/download', '/download/index.html']]) {
    const opened = mode(address, { signedIn: true });
    assert.equal(opened.went, file, address);
    assert.equal(opened.mode, 'go', address);
    assert.equal(opened.styles, '');
  }
  // Nothing else is sent anywhere, and a missing first page can't loop.
  assert.equal(mode('/docs/index.html').went, '');
  assert.equal(mode('/documents').went, '');
  assert.equal(mode('/').went, '');
});

test('a signed-in browser opens Home at "/", and the site by its sections', () => {
  assert.equal(mode('/', { signedIn: true }).mode, 'app');
  assert.equal(mode('/#features', { signedIn: true }).mode, 'site');
  assert.equal(mode('/#top', { signedIn: true }).mode, 'site');
});

test('a link pasted over the open page is opened, not ignored', () => {
  // Only the fragment changes, so the browser loads nothing by itself.
  for (const link of ['/#roomInvite=token', '/#accountInvite=token', '/#magic=old']) {
    const page = mode('/');
    page.to(link);
    assert.equal(page.reloads, 1, link);
  }
  const page = mode('/');
  page.to('/#features');
  page.to('/#top');
  assert.equal(page.reloads, 0);
  // Home asked for a part of the site, and the site asked for Home.
  const home = mode('/', { signedIn: true });
  home.to('/#features');
  assert.equal(home.reloads, 1);
  const site = mode('/#features', { signedIn: true });
  site.to('/');
  assert.equal(site.reloads, 1);
});

test('a page brought back by the Back button is checked against the session', () => {
  const page = mode('/');
  page.back();
  assert.equal(page.reloads, 0);
  page.sign('1');
  page.back();
  assert.equal(page.reloads, 1);
});

test('a session from before the site existed is found once', async () => {
  // No mark at all: ask the server, remember the answer, open Home.
  const old = mode('/', { mark: null, me: { status: 200, body: { kind: 'user' } } });
  assert.equal(old.mode, 'site');
  assert.deepEqual(old.asked, ['/api/auth/me']);
  await old.settled();
  assert.equal(old.mark, '1');
  assert.equal(old.reloads, 1);
  // Nobody, or a guest of some call: the site stays, and isn't asked again.
  for (const me of [{ status: 401 }, { status: 200, body: { kind: 'guest' } }]) {
    const visitor = mode('/', { mark: null, me });
    await visitor.settled();
    assert.equal(visitor.mark, '0');
    assert.equal(visitor.reloads, 0);
  }
  // A server that can't say, or no network: nothing is concluded.
  for (const me of [{ status: 502 }, undefined]) {
    const unknown = mode('/', { mark: null, me });
    await unknown.settled();
    assert.equal(unknown.mark, null);
    assert.equal(unknown.reloads, 0);
  }
  // First seen at a part of the site: asked when the page reaches "/" itself, and only once.
  const part = mode('/#features', { mark: null, me: { status: 200, body: { kind: 'user' } } });
  assert.deepEqual(part.asked, []);
  part.to('/');
  assert.deepEqual(part.asked, ['/api/auth/me']);
  part.to('/#top');
  part.to('/');
  assert.equal(part.asked.length, 1);
  await part.settled();
  assert.equal(part.mark, '1');
  assert.equal(part.reloads, 1);
  // An answer that comes after another tab signed in is not written over it.
  const slow = mode('/', { mark: null, me: { status: 401, hold: true } });
  slow.sign('1');
  slow.answer();
  await slow.settled();
  assert.equal(slow.mark, '1');
  assert.equal(slow.reloads, 1);
  // Known either way, a part of the site, the app, or no storage: no question.
  assert.deepEqual(mode('/').asked, []);
  assert.deepEqual(mode('/', { signedIn: true }).asked, []);
  assert.deepEqual(mode('/#features', { mark: null }).asked, []);
  assert.deepEqual(mode('/?room=abc', { mark: null }).asked, []);
  assert.deepEqual(mode('/', { mark: null, storage: false }).asked, []);
});

const shelf = () => {
  const marks = new Map<string, string>();
  return { marks, storage: { getItem: (key: string) => marks.get(key) ?? null, setItem: (key: string, value: string) => void marks.set(key, value) } };
};

test('signing in is remembered, and forgetting it leads back to the site', () => {
  const { marks, storage } = shelf();
  assert.equal(opensHome(storage), false);
  rememberSignedIn(true, storage);
  assert.equal(marks.get('cubie.signedin'), '1');
  assert.equal(opensHome(storage), true);
  let went = '';
  showSite(storage, url => { went = url; });
  assert.equal(went, '/');
  assert.equal(marks.get('cubie.signedin'), '0');
  rememberSignedIn(false, storage);
  assert.equal(marks.get('cubie.signedin'), '0');
});

test('storage that can\'t be written still leads somewhere that reloads', () => {
  const full = () => { throw new Error('full'); };
  const blocked = () => { throw new Error('blocked'); };
  let went = '';
  const go = (url: string) => { went = url; };
  // A mark that can't be cleared would bring the app back at "/": the site is asked for by name.
  showSite({ getItem: () => '1', setItem: () => {} }, go);
  assert.equal(went, '/#top');
  showSite({ getItem: () => '1', setItem: full }, go);
  assert.equal(went, '/#top');
  showSite({ getItem: () => '1', setItem: full }, go, '1 1');
  assert.equal(went, '/#top');
  // No mark, or nothing readable: "/" is the public page already.
  showSite({ getItem: () => null, setItem: full }, go);
  assert.equal(went, '/');
  showSite({ getItem: blocked, setItem: blocked }, go);
  assert.equal(went, '/');
  // A sign-in that can't be kept: "/" won't open Home, and Lobby keeps Home's address at /signin.
  const readOnly = { getItem: () => null, setItem: full };
  rememberSignedIn(true, readOnly);
  assert.equal(opensHome(readOnly), false);
  assert.equal(opensHome({ getItem: blocked, setItem: blocked }), false);
});

test('a late "nobody is signed in" is not written over another tab\'s sign-in', async () => {
  const { marks, storage } = shelf();
  const other = shelf().storage;
  other.getItem = storage.getItem; other.setItem = storage.setItem;
  // This tab asks who is signed in; meanwhile another tab signs in; then the 401 arrives.
  // From "1" too: the session ran out, and the other tab's sign-in writes the same "1" again.
  for (const start of [null, '0', '1']) {
    marks.clear();
    if (start === '1') rememberSignedIn(true, other);
    else if (start !== null) marks.set('cubie.signedin', start);
    const before = signedInMark(storage);
    await new Promise(later => setTimeout(later, 2));
    rememberSignedIn(true, other);
    assert.notEqual(signedInMark(storage), before, `from ${start}`);
    rememberSignedIn(false, storage, before);
    assert.equal(marks.get('cubie.signedin'), '1', `from ${start}`);
    // The public page isn't forced either: the address is loaded again under the newer mark.
    let went = '';
    showSite(storage, url => { went = url; }, before);
    assert.equal(went, '/');
    assert.equal(marks.get('cubie.signedin'), '1', `from ${start}`);
    // Nothing changed meanwhile: the answer is recorded.
    const unchanged = signedInMark(storage);
    rememberSignedIn(false, storage, unchanged);
    assert.equal(marks.get('cubie.signedin'), '0', `from ${start}`);
  }
  // Signing in is always recorded, and so is what this tab did itself.
  marks.set('cubie.signedin', '0');
  rememberSignedIn(true, storage, signedInMark(storage));
  assert.equal(marks.get('cubie.signedin'), '1');
  rememberSignedIn(false, storage);
  assert.equal(marks.get('cubie.signedin'), '0');
  // An answer from the server is no sign-in: only this tab's own doing moves the date.
  const dated = marks.get('cubie.signedin.at');
  await new Promise(later => setTimeout(later, 2));
  rememberSignedIn(true, storage, signedInMark(storage));
  assert.equal(marks.get('cubie.signedin.at'), dated);
  assert.equal(signedInMark({ getItem: () => { throw new Error('blocked'); }, setItem: () => {} }), null);
});

test('a browser that refuses storage altogether still gets the app', () => {
  // Reading `localStorage` itself throws there (site data blocked by policy).
  const before = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, get() { throw new DOMException('denied', 'SecurityError'); } });
  try {
    rememberSignedIn(true);
    rememberSignedIn(false);
    assert.equal(opensHome(), false);
    let went = '';
    showSite(undefined, url => { went = url; });
    assert.equal(went, '/');
    assert.equal(kept('cubie.name'), null);
    keep('cubie.name', 'Anna');
  } finally {
    if (before) Object.defineProperty(globalThis, 'localStorage', before); else delete (globalThis as { localStorage?: unknown }).localStorage;
  }
});

test('markdown pages: front matter, headings to link to, typographic quotes', () => {
  // Raw HTML in a page is text, and a link can't run anything: these pages share an origin with the app.
  assert.equal(markdown('<script>alert(1)</script>').includes('<script'), false);
  assert.match(markdown('Press <kbd>M</kbd> <img src=x onerror=alert(1)>'), /&lt;kbd&gt;M&lt;\/kbd&gt; &lt;img src=x onerror=alert\(1\)&gt;/);
  assert.match(markdown('[Docs](/docs/install/ "Install") and <https://example.com/a?b=1&c=2>'), /<a href="\/docs\/install\/" title="Install">Docs<\/a> and <a href="https:\/\/example\.com\/a\?b=1&amp;c=2">/);
  assert.equal(destination('mailto:hello@example.com'), 'mailto:hello@example.com');
  for (const bad of ['[x](javascript:alert(1))', '[x](JaVaScript:alert(1))', '[x](data:text/html,hi)', '![x](javascript:alert(1))', '[x](vbscript:x)'])
    assert.throws(() => markdown(bad), /only http, https and mailto/, bad);
  assert.throws(() => destination('java\tscript:alert(1)'), /only http/);
  // Nothing stripped on the way out can hide a scheme from the check: a no-break space, a wide one, a byte-order mark.
  for (const space of [' ', ' ', '﻿', '  \t', ' '])
    assert.throws(() => markdown(`[x](<${space}javascript:alert(1)>)`), /only http, https and mailto/, JSON.stringify(space));
  assert.throws(() => destination(' javascript:alert(1)'), /only http/);
  assert.throws(() => destination('java script:alert(1)'), /only http/);
  assert.equal(destination(' https://example.com/ '), 'https://example.com/');
  // A checked address is the address that was written.
  assert.match(markdown('[PDF](</docs/a file.pdf>)'), /href="\/docs\/a%20file\.pdf"/);
  assert.equal(destination(' https://example.com/a b '), 'https://example.com/a%20b');
  // Entities in an address or a title are read once and written once, and can't spell a scheme the check doesn't see.
  assert.match(markdown('[x](https://example.test/?a=1&amp;b=2 "A &quot;title&quot; &mdash; &#169;")'), /href="https:\/\/example\.test\/\?a=1&amp;b=2" title="A &quot;title&quot; &amp;mdash; ©"/);
  for (const bad of ['[x](javascript&#58;alert(1))', '[x](javascript&#x3A;alert(1))', '[x](&#106;avascript:alert(1))', '![x](&#x6A;avascript&#58;x)'])
    assert.throws(() => markdown(bad), /only http, https and mailto/, bad);
  assert.equal(destination('javascript&colon;alert(1)'), 'javascript&colon;alert(1)');
  assert.match(markdown('[x](javascript&colon;alert(1))'), /href="javascript&amp;colon;alert\(1\)"/);
  assert.equal(plain('&amp;#58; &#0; &#9999999;'), '&#58; \ufffd \ufffd');
  // Headings that would share an id each get one of their own.
  assert.deepEqual([...markdown('## Example\n\n## Example\n\n## Example 2\n\n## Example').matchAll(/id="([^"]+)"/g)].map(found => found[1]),
    ['example', 'example-2', 'example-2-2', 'example-3']);
  // A release's screenshots are linked from the site's root: the page is served at more than one address.
  assert.match(markdown('![The menu](0.6.0/menu.png)', { images: '/releases/' }), /<img src="\/releases\/0\.6\.0\/menu\.png" alt="The menu"/);
  assert.match(markdown('![Far](https://example.com/a.png)', { images: '/releases/' }), /src="https:\/\/example\.com\/a\.png"/);
  assert.match(markdown('![Far](HTTPS://example.com/a.png)', { images: '/releases/' }), /src="HTTPS:\/\/example\.com\/a\.png"/);
  assert.deepEqual(frontMatter('---\ntitle: "The pill"\norder: 3\n---\n\nText'), { meta: { title: 'The pill', order: '3' }, body: '\nText' });
  assert.deepEqual(frontMatter('No front matter'), { meta: {}, body: 'No front matter' });
  assert.equal(slug('Rooms & invitations'), 'rooms-invitations');
  assert.equal(curl('it\'s "Join call", the others\' turn'), 'it’s “Join call”, the others’ turn');
  const html = markdown('## What\'s new\n\nUse `it\'s` here.\n\n## What\'s new', { shift: 1, prefix: 'v1.0.0-' });
  assert.match(html, /<h3 id="v1\.0\.0-what-s-new">What’s new<\/h3>/);
  assert.match(html, /<h3 id="v1\.0\.0-what-s-new-2">/);
  assert.match(html, /<code>it&#39;s<\/code>/);
  assert.equal(day('2026-12-06'), '6 December 2026');
  assert.equal(day('soon'), 'soon');
});

test('every doc and release becomes a page with the site around it', () => {
  const docs = loadDocs();
  assert.ok(docs.length > 0);
  assert.deepEqual(docs.map(doc => doc.order), docs.map(doc => doc.order).sort((a, b) => a - b));
  const built = pages();
  assert.ok(built.has('docs/index.html') && built.has('releases/index.html'));
  for (const doc of docs) {
    assert.ok(doc.summary, `${doc.slug} needs a summary`);
    const page = built.get(`docs/${doc.slug}/index.html`)!;
    assert.match(page, /<link rel="stylesheet" href="\/site\.css" \/>/);
    assert.match(page, new RegExp(`<a href="/docs/${doc.slug}/" aria-current="page">`));
    // Links between the docs lead to pages that exist.
    for (const [, target] of page.matchAll(/href="\/docs\/([a-z0-9-]+)\/"/g)) assert.ok(built.has(`docs/${target}/index.html`), `${doc.slug} links to /docs/${target}/`);
  }
  assert.match(docsIndex(docs), /Documentation/);
  assert.match(docPage(docs[0], docs), /<nav class="doc-pager"/);
});

test('release notes: newest first, each with an address of its own', () => {
  const releases = loadReleases();
  const numbers = releases.map(release => release.version.split('.').map(Number));
  for (let i = 1; i < numbers.length; i++) {
    const [a, b] = [numbers[i - 1], numbers[i]];
    assert.ok(a[0] - b[0] || a[1] - b[1] || a[2] - b[2] > 0, `${releases[i - 1].version} comes before ${releases[i].version}`);
  }
  const page = releasesPage([{ version: '1.2.10', date: '2027-01-02', title: 'Tenth <b>', html: '<p>Body</p>' }, { version: '1.2.9', date: '2027-01-01', title: 'Ninth', html: '' }]);
  assert.match(page, /id="v1\.2\.10"[\s\S]*Latest[\s\S]*id="v1\.2\.9"/);
  assert.match(page, /Tenth &lt;b&gt;/);
  assert.equal(page.match(/Latest/g)!.length, 1);
  assert.match(fill('<!--site:latest-->', [{ version: '1.2.10', date: '', title: 'Tenth', html: '' }]), /href="\/releases\/#v1\.2\.10"/);
  assert.match(fill('<!--site:latest-->', []), /Invite-only alpha/);
});

test('the home page is filled in, and the download page carries the same header and footer', () => {
  const home = fill(index);
  assert.doesNotMatch(home, /<!--site:/);
  const { header, footer } = partials();
  const squeeze = (html: string) => html.replace(/\s+/g, ' ').trim();
  const download = squeeze(downloadTemplate());
  assert.ok(download.includes(squeeze(header)), 'deploy/download/index.html: copy site/partials/header.html into it again');
  assert.ok(download.includes(squeeze(footer)), 'deploy/download/index.html: copy site/partials/footer.html into it again');
  assert.match(download, /@TERMINAL_INSTALL@/);
});
