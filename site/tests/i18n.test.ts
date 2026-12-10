// The landing page's words in every ready language: same keys as English, nothing
// empty, "sandbox" never translated, and the first screen short enough to fit.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { READY, strings } from '../src/i18n/index.ts';

const en = strings('en');
const others = READY.filter((l) => l !== 'en');

test('every ready language has exactly the English keys', () => {
  for (const lang of others) {
    assert.deepEqual(Object.keys(strings(lang)).sort(), Object.keys(en).sort(), lang);
  }
});

test('no string is empty', () => {
  for (const lang of READY) {
    for (const [key, value] of Object.entries(strings(lang))) {
      assert.ok(value.trim().length > 0, `${lang}.${key} is empty`);
    }
  }
});

test('sandbox is never translated', () => {
  for (const lang of others) {
    const s = strings(lang) as Record<string, string>;
    for (const [key, value] of Object.entries(en)) {
      if (/sandbox/i.test(value)) assert.match(s[key], /sandbox/i, `${lang}.${key}`);
    }
  }
  assert.doesNotMatch(JSON.stringify(strings('tr')), /kum havuz/i);
});

test('the first screen fits', () => {
  for (const lang of READY) {
    const s = strings(lang);
    assert.ok(s.lead.length <= 190, `${lang}.lead is ${s.lead.length} long`);
    for (const k of ['p1', 'p2', 'p3', 'p4'] as const) {
      assert.ok(s[k].length <= 130, `${lang}.${k} is ${s[k].length} long`);
    }
  }
});
