// The landing page's words, one JSON file per language (docs/plan/2026-12-10-site-redesign.md §11).
// English is the source; a language is READY once its file exists and passes tests/i18n.test.ts.
import en from './en.json' with { type: 'json' };
import tr from './tr.json' with { type: 'json' };
import zhCn from './zh-cn.json' with { type: 'json' };
import es from './es.json' with { type: 'json' };

export type Lang = 'en' | 'tr' | 'zh-cn' | 'es';

export type Strings = typeof en;

/** Every language the site speaks, with the path its landing page lives at. */
export const LANGS: readonly { lang: Lang; label: string; path: string }[] = [
  { lang: 'en', label: 'English', path: '' },
  { lang: 'tr', label: 'Türkçe', path: 'tr/' },
  { lang: 'zh-cn', label: '简体中文', path: 'zh-cn/' },
  { lang: 'es', label: 'Español', path: 'es/' },
];

const FILES: Partial<Record<Lang, Strings>> = { en, tr, 'zh-cn': zhCn, es };

/** Languages whose landing page is built. */
export const READY: readonly Lang[] = LANGS.map((l) => l.lang).filter((l) => l in FILES);

/** The words of `lang`; a language without its file is a programming error. */
export function strings(lang: Lang): Strings {
  const s = FILES[lang];
  if (!s) throw new Error(`no landing strings for ${lang}`);
  return s;
}
