// Checks on the built landing page (run after `pnpm build`): links come from the base,
// content shows without script, nothing loads from another origin, and no release is
// promised before there is one.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { join } from 'node:path';
import { READY, LANGS, strings } from '../src/i18n/index.ts';
import { RELEASED } from '../src/site.ts';

const dist = new URL('../dist/', import.meta.url).pathname;
const config = readFileSync(new URL('../astro.config.mjs', import.meta.url), 'utf8');
const base = /base:\s*'([^']*)'/.exec(config)?.[1] ?? '/';
const page = (path: string) => readFileSync(join(dist, path, 'index.html'), 'utf8');
const text = (html: string) =>
  html.replace(/&#39;|&#x27;/g, "'").replace(/&quot;/g, '"').replace(/&amp;/g, '&');
const css = () =>
  readdirSync(join(dist, '_astro'))
    .filter((f) => f.endsWith('.css'))
    .map((f) => readFileSync(join(dist, '_astro', f), 'utf8'))
    .join('\n');

test('internal links come from the base', () => {
  const html = page('');
  for (const [, url] of html.matchAll(/(?:href|src)="(\/[^"]*)"/g)) {
    assert.ok(url.startsWith(base), `${url} does not start with ${base}`);
  }
  for (const l of LANGS.filter((x) => READY.includes(x.lang))) {
    assert.ok(html.includes(`href="${base}${l.path}"`), `no link to ${l.lang}`);
  }
});

test('content shows without script', () => {
  const all = css();
  assert.match(all, /\.js \.rv/, 'the reveal must be scoped to .js');
  assert.doesNotMatch(all.replace(/\.js \.rv[^{]*\{[^}]*\}/g, ''), /\.rv\{[^}]*opacity:0/);
  const html = text(page(''));
  const s = strings('en');
  assert.match(html, /<h1[^>]*>[^<]*Yes,[\s\S]*?Chef\.[\s\S]*?<\/h1>/);
  for (const key of ['whatTitle', 'teamTitle', 'neverTitle', 'awayTitle', 'checkedTitle', 'trustTitle', 'insTitle', 'invTitle'] as const) {
    assert.ok(html.includes(s[key]), `missing heading ${key}: ${s[key]}`);
  }
});

test('nothing loads from another origin', () => {
  const html = page('');
  assert.doesNotMatch(html, /fonts\.googleapis|fonts\.gstatic/);
  assert.doesNotMatch(html, /<script[^>]+src="https?:/);
  assert.doesNotMatch(html, /<link[^>]+rel="stylesheet"[^>]+href="https?:/);
});

test('no release is promised before there is one', () => {
  if (RELEASED) return;
  assert.doesNotMatch(page(''), /brew install|openchef-installer/);
});

test('every ready language has its own landing page', () => {
  for (const l of LANGS.filter((x) => x.lang !== 'en' && READY.includes(x.lang))) {
    const html = text(page(l.path));
    const htmlLang = l.lang === 'zh-cn' ? 'zh-CN' : l.lang;
    assert.match(html, new RegExp(`<html lang="${htmlLang}"`), `${l.lang} lang attribute`);
    const s = strings(l.lang);
    for (const key of ['lead', 'whatTitle', 'teamTitle', 'neverTitle', 'awayTitle', 'checkedTitle', 'trustTitle', 'insTitle', 'invTitle'] as const) {
      assert.ok(html.includes(s[key]), `${l.lang}: missing ${key}`);
    }
  }
});

test('every ready language has its install and quickstart pages', () => {
  for (const l of LANGS.filter((x) => x.lang !== 'en' && READY.includes(x.lang))) {
    for (const p of ['start/install/', 'start/quickstart/']) {
      // A page not yet translated is Starlight's English fallback: same title as English.
      const title = (html: string) => /<title>([^<]*)<\/title>/.exec(html)?.[1];
      assert.notEqual(title(page(`${l.path}${p}`)), title(page(p)), `${l.lang} ${p} is still the English fallback`);
    }
  }
});

test('search engines can find and read the site', () => {
  const robots = readFileSync(join(dist, 'robots.txt'), 'utf8');
  assert.match(robots, /^Sitemap: https:\/\/\S+\/sitemap-index\.xml$/m);
  const html = page('');
  const ld = /<script type="application\/ld\+json">([\s\S]*?)<\/script>/.exec(html)?.[1];
  assert.ok(ld, 'no structured data');
  const data = JSON.parse(ld);
  assert.equal(data['@type'], 'SoftwareApplication');
  assert.equal(data.offers.price, '0');
  assert.match(html, /<meta property="og:url"/);
  assert.match(html, /<meta name="twitter:card" content="summary_large_image"/);
});
