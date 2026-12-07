/// <reference types="node" />
// The public site's written pages, made at build time: the docs from
// site/docs/*.md and the release notes from releases/*.md at the repository
// root. Plain HTML comes out, with the header, footer and stylesheet the home
// page uses; no script runs in the visitor's browser to show them.
import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { Marked } from 'marked';
import type { Plugin } from 'vite';

const here = fileURLToPath(new URL('.', import.meta.url));
const DOCS = join(here, 'docs');
const PARTIALS = join(here, 'partials');
const RELEASES = join(here, '../../../releases');
const DOWNLOAD = join(here, '../../../deploy/download/index.html');
const VERSION = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/;
const IMAGE = /^[a-z0-9][a-z0-9._-]*\.(png|jpe?g|webp|gif)$/;
const IMAGE_TYPES: Record<string, string> = { png: 'image/png', jpg: 'image/jpeg', jpeg: 'image/jpeg', webp: 'image/webp', gif: 'image/gif' };

export type Doc = { slug: string; title: string; summary: string; section: string; order: number; html: string };
export type Release = { version: string; date: string; title: string; html: string };

export const escape = (text: string) =>
  text.replace(/[&<>"]/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' })[c]!);
/** "Rooms & invitations" → "rooms-invitations". */
export const slug = (text: string) =>
  text.toLowerCase().replace(/<[^>]+>/g, '').replace(/[^\p{L}\p{N}]+/gu, '-').replace(/^-|-$/g, '');

/** it's → it’s, "Join" → “Join”, where both quotes are in one run of text. */
export const curl = (text: string) =>
  text.replace(/"([^"]*)"/g, '“$1”').replace(/(\p{L})'(?=\p{L})/gu, '$1’').replace(/(\p{L}s)'(?=\s|$)/gu, '$1’');

/** `key: value` lines between two `---` lines, then the text. */
export function frontMatter(source: string): { meta: Record<string, string>; body: string } {
  const match = /^---\n([\s\S]*?)\n---(?:\n|$)([\s\S]*)$/.exec(source.replace(/\r\n/g, '\n'));
  if (!match) return { meta: {}, body: source };
  const meta: Record<string, string> = {};
  for (const line of match[1].split('\n')) {
    const field = /^([a-z]+):\s*(.*)$/.exec(line.trim());
    if (field) meta[field[1]] = field[2].replace(/^(["'])(.*)\1$/, '$2');
  }
  return { meta, body: match[2] };
}

/** `&amp;` and `&#58;` in a link's address or title, as the characters they
 *  stand for: Markdown allows them there, and they are escaped again, once,
 *  on the way out. Other named entities stay as they were typed. */
const NAMED: Record<string, string> = { amp: '&', lt: '<', gt: '>', quot: '"', apos: "'" };
export const plain = (text: string): string =>
  text.replace(/&(?:#(\d{1,7})|#x([0-9a-f]{1,6})|(amp|lt|gt|quot|apos));/gi, (_, decimal?: string, hex?: string, name?: string) => {
    if (name) return NAMED[name.toLowerCase()];
    const point = decimal ? Number(decimal) : parseInt(hex!, 16);
    return point > 0 && point <= 0x10ffff ? String.fromCodePoint(point) : '\ufffd';
  });

/** Where a link or picture may point: this site, the web, or an email
 *  address. Anything else (`javascript:`, `data:`…) stops the build: these
 *  pages are served from the origin the signed-in app runs on. */
export function destination(href: string): string {
  // The address as it will be published: entities read as a browser would
  // read them, no control characters, nothing around it (any Unicode space),
  // and "/docs/a file.pdf" still that file.
  const address = plain(href).replace(/[\u0000-\u001f\u007f]/g, '').trim().replace(/ /g, '%20');
  // What is judged is what is published, less any space left inside it, so
  // nothing removed above or ignored by a browser can hide a scheme.
  const bare = address.replace(/\s/g, '');
  if (/^[a-z][a-z0-9+.-]*:/i.test(bare) && !/^(https?|mailto):/i.test(bare)) throw new Error(`A page links to "${href}": only http, https and mailto addresses may be linked.`);
  return address;
}

/** Markdown to HTML. Raw HTML in a page is shown as text, never run.
 *  Headings get ids to link to; `shift` moves them down
 *  (a release's `## item` sits under the release's own `<h2>`). */
export function markdown(text: string, { shift = 0, prefix = '', images = '' } = {}): string {
  const ids = new Set<string>();
  const marked = new Marked({
    gfm: true,
    // Typed quotes become typographic ones: it’s, “Join call”. Code is left alone.
    walkTokens(token) {
      if (token.type === 'text' && !('tokens' in token && token.tokens?.length)) token.text = curl(token.text);
    },
    renderer: {
      heading({ tokens, depth, text: raw }) {
        const level = Math.min(6, depth + shift);
        // "Example" twice, then "Example 2": every id is one nothing else has.
        const base = prefix + (slug(raw) || 'section');
        let id = base;
        for (let n = 2; ids.has(id); n++) id = `${base}-${n}`;
        ids.add(id);
        return `<h${level} id="${id}">${this.parser.parseInline(tokens)}</h${level}>\n`;
      },
      // A release links its screenshots beside its file: on the page they
      // are under `images`, whatever address the page was asked for by.
      image({ href, text: alt }) {
        const address = destination(href);
        const src = /^[a-z][a-z0-9+.-]*:|^\//i.test(address) ? address : images + address;
        return `<img src="${escape(src)}" alt="${escape(alt)}" loading="lazy" />`;
      },
      link({ href, title, tokens }) {
        return `<a href="${escape(destination(href))}"${title ? ` title="${escape(plain(title))}"` : ''}>${this.parser.parseInline(tokens)}</a>`;
      },
      html({ text: raw }) { return escape(raw); },
    },
  });
  return marked.parse(text, { async: false });
}

export function loadDocs(dir = DOCS): Doc[] {
  const docs = readdirSync(dir).filter(name => name.endsWith('.md')).map((name): Doc => {
    const { meta, body } = frontMatter(readFileSync(join(dir, name), 'utf8'));
    const id = name.slice(0, -3);
    if (!/^[a-z0-9]+(-[a-z0-9]+)*$/.test(id)) throw new Error(`site/docs/${name}: name a page in lower-case words joined by "-".`);
    if (!meta.title || !meta.section) throw new Error(`site/docs/${name}: needs "title:" and "section:" at the top.`);
    return { slug: id, title: meta.title, summary: meta.summary ?? '', section: meta.section, order: Number(meta.order ?? 100), html: markdown(body) };
  });
  return docs.sort((a, b) => a.order - b.order || a.title.localeCompare(b.title));
}

export function loadReleases(dir = RELEASES): Release[] {
  const parts = (version: string) => version.split('.').map(Number);
  return readdirSync(dir).filter(name => name.endsWith('.md') && VERSION.test(name.slice(0, -3))).map((name): Release => {
    const { meta, body } = frontMatter(readFileSync(join(dir, name), 'utf8'));
    const version = name.slice(0, -3);
    return { version, date: meta.date ?? '', title: meta.title ?? `Cubie ${version}`, html: markdown(body, { shift: 1, prefix: `v${version}-`, images: '/releases/' }) };
  }).sort((a, b) => {
    const [x, y] = [parts(a.version), parts(b.version)];
    return y[0] - x[0] || y[1] - x[1] || y[2] - x[2];
  });
}

const partial = (name: string) => readFileSync(join(PARTIALS, `${name}.html`), 'utf8');
/** "2026-12-06" → "6 December 2026". */
export function day(date: string): string {
  const at = new Date(`${date}T00:00:00Z`);
  return Number.isNaN(at.getTime()) ? date : at.toLocaleDateString('en-GB', { day: 'numeric', month: 'long', year: 'numeric', timeZone: 'UTC' });
}

function shell({ title, description, page, main }: { title: string; description: string; page: string; main: string }): string {
  return `<!doctype html>
<html lang="en">
  <head>
    <meta charset="UTF-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1.0" />
    <link rel="icon" href="/favicon.ico" sizes="16x16 24x24 32x32 48x48 64x64 128x128 256x256" />
    <link rel="icon" href="/favicon.svg" type="image/svg+xml" sizes="any" />
    <meta name="color-scheme" content="light dark" />
    <meta name="description" content="${escape(description)}" />
    <title>${escape(title)}</title>
    <link rel="stylesheet" href="/site.css" />
  </head>
  <body>
    <div class="site" data-page="${page}">
${partial('header')}
      <main>
${main}
      </main>
${partial('footer')}
    </div>
  </body>
</html>
`;
}

/** The docs' pages in the order they read, grouped as the side list shows them. */
function sections(docs: Doc[]): [string, Doc[]][] {
  const grouped = new Map<string, Doc[]>();
  for (const doc of docs) grouped.set(doc.section, [...(grouped.get(doc.section) ?? []), doc]);
  return [...grouped];
}
function docsNav(docs: Doc[], current: string): string {
  return `<nav class="docs-nav" aria-label="Documentation">${sections(docs).map(([name, pages]) =>
    `<div><b>${escape(name)}</b>${pages.map(doc =>
      `<a href="/docs/${doc.slug}/"${doc.slug === current ? ' aria-current="page"' : ''}>${escape(doc.title)}</a>`).join('')}</div>`).join('')}</nav>`;
}
export function docsIndex(docs: Doc[]): string {
  const cards = sections(docs).map(([name, pages]) =>
    `<h2 id="${slug(name)}">${escape(name)}</h2><div class="doc-cards">${pages.map(doc =>
      `<a href="/docs/${doc.slug}/"><b>${escape(doc.title)}</b><span>${escape(doc.summary)}</span></a>`).join('')}</div>`).join('\n');
  return shell({
    title: 'Cubie documentation',
    description: 'How to install Cubie, make and join calls, share your screen, and keep transcripts, recordings and summaries.',
    page: 'docs',
    main: `<div class="docs wrap">${docsNav(docs, '')}
<article class="doc"><h1>Documentation</h1>
<p class="lede">How Cubie works, a page at a time. We’re still writing: if something you need isn’t here yet, it’s on its way.</p>
<div class="prose index">${cards}</div></article></div>`,
  });
}
export function docPage(doc: Doc, docs: Doc[]): string {
  const at = docs.indexOf(doc);
  const [before, after] = [docs[at - 1], docs[at + 1]];
  const link = (other: Doc | undefined, label: string) =>
    other ? `<a href="/docs/${other.slug}/"><small>${label}</small>${escape(other.title)}</a>` : '<span></span>';
  return shell({
    title: `${doc.title} · Cubie docs`,
    description: doc.summary,
    page: 'docs',
    main: `<div class="docs wrap">${docsNav(docs, doc.slug)}
<article class="doc"><h1>${escape(doc.title)}</h1>
${doc.summary ? `<p class="lede">${escape(doc.summary)}</p>` : ''}
<div class="prose">${doc.html}</div>
<nav class="doc-pager" aria-label="More pages">${link(before, 'Before this')}${link(after, 'Next')}</nav></article></div>`,
  });
}
export function releasesPage(releases: Release[]): string {
  const list = releases.map((release, index) => `<section class="release" id="v${release.version}">
<aside><a class="ver" href="#v${release.version}">${release.version}</a><time datetime="${escape(release.date)}">${escape(day(release.date))}</time>${index === 0 ? '<span class="tag"><span class="dot"></span>Latest</span>' : ''}</aside>
<div><h2 class="title">${escape(release.title)}</h2><div class="prose">${release.html}</div></div>
</section>`).join('\n');
  return shell({
    title: 'What’s new in Cubie',
    description: 'Release notes for Cubie on the Mac, Windows, iPhone and the web.',
    page: 'releases',
    main: `<div class="wrap"><div class="page-head"><h1>What’s new</h1>
<p class="lede">Every release of Cubie, newest first. The Mac app updates itself; on Windows, <a href="/download/#windows">download it again</a> for a newer version.</p></div>
${list || '<p class="lede">No releases yet.</p>'}</div>`,
  });
}
/** The line over the home page's headline. */
export function latestTag(releases: Release[]): string {
  const latest = releases[0];
  return latest
    ? `<a class="tag latest" href="/releases/#v${latest.version}"><span class="dot"></span><span><b>New in ${latest.version}</b> · ${escape(latest.title)}</span></a>`
    : '<span class="tag latest"><span class="dot"></span>Invite-only alpha</span>';
}
/** The home page, with the pieces every page shares put in. */
export function fill(html: string, releases = loadReleases()): string {
  return html.replace('<!--site:header-->', () => partial('header')).replace('<!--site:footer-->', () => partial('footer'))
    .replace('<!--site:latest-->', () => latestTag(releases));
}

/** Every written page, by the path it is published at. */
export function pages(): Map<string, string> {
  const docs = loadDocs();
  const out = new Map<string, string>([['docs/index.html', docsIndex(docs)], ['releases/index.html', releasesPage(loadReleases())]]);
  for (const doc of docs) out.set(`docs/${doc.slug}/index.html`, docPage(doc, docs));
  return out;
}
/** A release's screenshots: releases/0.6.0/menu.png is published at /releases/0.6.0/menu.png. */
export function releaseImages(dir = RELEASES): Map<string, string> {
  const out = new Map<string, string>();
  for (const version of readdirSync(dir).filter(name => VERSION.test(name))) {
    for (const name of readdirSync(join(dir, version)).filter(name => IMAGE.test(name))) out.set(`releases/${version}/${name}`, join(dir, version, name));
  }
  return out;
}

export function sitePages(): Plugin {
  return {
    name: 'cubie-site',
    transformIndexHtml: {
      order: 'pre',
      handler: (html, context) => (context.filename.endsWith('/index.html') ? fill(html) : html),
    },
    // While developing: the same pages, made on request, and the download
    // page as deploy/render-site.py publishes it (with a sample command).
    configureServer(server) {
      server.watcher.add([DOCS, PARTIALS, RELEASES, DOWNLOAD]);
      server.watcher.on('all', (_event, file) => {
        if ([DOCS, PARTIALS, RELEASES, DOWNLOAD].some(root => file.startsWith(root))) server.ws.send({ type: 'full-reload' });
      });
      server.middlewares.use((request, response, next) => {
        const path = (request.url ?? '').split(/[?#]/)[0];
        const html = async (page: string) => {
          response.setHeader('Content-Type', 'text/html; charset=utf-8');
          response.end(await server.transformIndexHtml(path, page));
        };
        const bare = /^\/(docs(?:\/[a-z0-9-]+)?|releases|download)$/.exec(path);
        if (bare) { response.statusCode = 302; response.setHeader('Location', `${path}/`); response.end(); return; }
        void (async () => {
          if (path === '/download/' || path === '/download/index.html') {
            return html(readFileSync(DOWNLOAD, 'utf8').replace('@TERMINAL_INSTALL@',
              '<section id="terminal"><h2>Install using Terminal</h2><pre class="cmd"><code>curl -fsSL --proto-redir \'=https\' https://cubie.example/download/install.sh | sh</code></pre><p>Puts Cubie in Applications and opens it. Cubie checks for updates automatically.</p></section>'));
          }
          // The apps themselves aren't here: say so, or the page's check for
          // a Windows build is answered by the home page and passes.
          if (path.startsWith('/download/')) { response.statusCode = 404; response.end('Not in the preview'); return; }
          const image = /^\/(releases\/[^/]+\/[^/]+)$/.exec(path);
          const file = image && releaseImages().get(image[1]);
          if (file) {
            response.setHeader('Content-Type', IMAGE_TYPES[file.split('.').pop()!]);
            response.end(readFileSync(file));
            return;
          }
          // The same addresses the built site answers ("/docs/install/" and
          // "/docs/install/index.html"); a page that isn't there leads to
          // the first one rather than to the app.
          const page = /^\/(docs|releases)\/(?:([a-z0-9-]+)\/)?(?:index\.html)?$/.exec(path);
          const found = page && pages().get(`${page[1]}/${page[2] ? `${page[2]}/` : ''}index.html`);
          if (found) return html(found);
          if (page) { response.statusCode = 302; response.setHeader('Location', `/${page[1]}/`); response.end(); return; }
          next();
        })().catch(next);
      });
    },
    generateBundle() {
      for (const [fileName, source] of pages()) this.emitFile({ type: 'asset', fileName, source });
      for (const [fileName, file] of releaseImages()) this.emitFile({ type: 'asset', fileName, source: readFileSync(file) });
    },
  };
}

// The download page is published by the release scripts, not this build, so
// it carries its own copy of the header and footer: tests/site.test.ts fails
// when a copy falls behind.
export const downloadTemplate = () => (existsSync(DOWNLOAD) ? readFileSync(DOWNLOAD, 'utf8') : '');
export const partials = () => ({ header: partial('header'), footer: partial('footer') });
