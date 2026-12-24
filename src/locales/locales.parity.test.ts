import { describe, expect, it } from 'vitest';
import en from './en/translation.json';
import es from './es/translation.json';
import ja from './ja/translation.json';
import ko from './ko/translation.json';
import zh from './zh/translation.json';
import zhTW from './zh-TW/translation.json';

type Tree = { [key: string]: string | Tree };

function flatten(tree: Tree, prefix = '', out: Record<string, string> = {}) {
  for (const [key, value] of Object.entries(tree)) {
    const path = prefix ? `${prefix}.${key}` : key;
    if (typeof value === 'string') {
      out[path] = value;
    } else {
      flatten(value, path, out);
    }
  }
  return out;
}

function placeholders(value: string): string[] {
  return [...value.matchAll(/\{\{\s*([^}\s]+)\s*\}\}/g)].map((match) => match[1]).sort();
}

const base = flatten(en.translation as Tree);
const locales: Record<string, Record<string, string>> = {
  es: flatten(es.translation as Tree),
  ja: flatten(ja.translation as Tree),
  ko: flatten(ko.translation as Tree),
  zh: flatten(zh.translation as Tree),
  'zh-TW': flatten(zhTW.translation as Tree),
};

// Strings that are legitimately the same as English: names, licence ids, units
// and Spanish cognates. Anything else left in English is treated as untranslated.
//
// This check fails the suite when a key's value in another locale is identical to
// the English value and contains a run of four or more Latin letters. If you add a
// key that really should read the same in a locale (a product name, a unit, a
// cognate), add its key path here: under '*' for every locale, or under the locale
// name. Otherwise translate it.
const SAME_AS_ENGLISH_ALLOWED: Record<string, string[]> = {
  '*': ['appName', 'about.licenseType', 'license.appStoreTitle'],
  es: [
    'dashboard.bytesPerSecond',
    'settings.unitDecimal',
    'settings.sectionLegal',
    'settings.updateChannelBeta',
    'sync.error',
    'common.error',
    'saveRules.tokensTitle',
    'saveRules.category.proxy',
  ],
};

describe('locale files', () => {
  it('has a non-empty English base', () => {
    expect(Object.keys(base).length).toBeGreaterThan(600);
    for (const [key, value] of Object.entries(base)) {
      expect(value.trim(), key).not.toBe('');
    }
  });

  describe.each(Object.entries(locales))('%s', (name, strings) => {
    it('defines exactly the same keys as English', () => {
      const missing = Object.keys(base).filter((key) => !(key in strings));
      const extra = Object.keys(strings).filter((key) => !(key in base));

      expect(missing).toEqual([]);
      expect(extra).toEqual([]);
    });

    it('has no empty values', () => {
      const empty = Object.keys(strings).filter((key) => strings[key].trim() === '');

      expect(empty).toEqual([]);
    });

    it('uses the same interpolation variables as English', () => {
      const mismatched = Object.keys(base).filter(
        (key) =>
          key in strings &&
          placeholders(base[key]).join(',') !== placeholders(strings[key]).join(','),
      );

      expect(mismatched).toEqual([]);
    });

    it('keeps save-rule template tokens such as {yyyy} untranslated', () => {
      const tokens = (value: string) =>
        [...value.matchAll(/(?<!\{)\{([A-Za-z_]+)\}(?!\})/g)].map((match) => match[1]).sort();
      const mismatched = Object.keys(base).filter(
        (key) => key in strings && tokens(base[key]).join(',') !== tokens(strings[key]).join(','),
      );

      expect(mismatched).toEqual([]);
    });

    it('does not leave English sentences untranslated', () => {
      const allowed = new Set([
        ...SAME_AS_ENGLISH_ALLOWED['*'],
        ...(SAME_AS_ENGLISH_ALLOWED[name] ?? []),
      ]);
      const untranslated = Object.keys(base).filter(
        (key) => strings[key] === base[key] && /[A-Za-z]{4,}/.test(base[key]) && !allowed.has(key),
      );

      expect(
        untranslated,
        `${name}: these keys have the same text as English. Translate them in ` +
          `src/locales/${name}/translation.json, or, if the text is meant to be identical ` +
          '(a name, unit or cognate), add the key to SAME_AS_ENGLISH_ALLOWED in this file.',
      ).toEqual([]);
    });
  });
});
