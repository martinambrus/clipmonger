// The extension's texts in the chosen language: the setting's catalog, then
// the fallback's, then English. No gi:// imports: preferences load this too.
import { CATALOGS } from './catalog.js';

export interface LanguageChoice {
  /** `ui.locale`: a language tag, or "system". */
  locale: string;
  /** `ui.fallback_locale`. */
  fallback: string;
  /** The session's languages, most wanted first (GLib.get_language_names()). */
  system: readonly string[];
}
type Catalogs = Record<string, Record<string, string>>;

const isEnglish = (tag: string) => tag.split('-')[0].toLowerCase() === 'en';

/** The catalog a setting stands for: "en", a tag in `catalogs`, or null. */
function resolve(catalogs: Catalogs, setting: string, system: readonly string[]): string | null {
  const wanted = setting.toLowerCase() === 'system'
    // `sk_SK.UTF-8@mod` is the tag sk-SK.
    ? system.map((name) => name.replace(/[.@].*$/, '').replace(/_/g, '-'))
      .filter((tag) => tag !== '' && tag !== 'C' && tag !== 'POSIX')
    : [setting];
  const tags = Object.keys(catalogs).filter((tag) => tag !== 'en');
  for (const name of wanted) {
    const parts = name.split('-');
    for (; parts.length > 0; parts.pop()) {
      const tried = parts.join('-').toLowerCase();
      const found = tags.find((tag) => tag.toLowerCase() === tried);
      if (found) return found;
    }
    if (isEnglish(name)) return 'en';
  }
  return null;
}

/** The text of `id` with its `{name}` placeholders filled from `values`. */
export function translate(catalogs: Catalogs, id: string, choice: LanguageChoice,
  values: Record<string, string> = {}): string {
  const first = resolve(catalogs, choice.locale, choice.system);
  const chain = first === 'en' ? [] : [first, resolve(catalogs, choice.fallback, choice.system)];
  const found = [...chain, 'en'].map((tag) => (tag === null ? undefined : catalogs[tag]?.[id]))
    .find((text) => text !== undefined);
  return (found ?? id).replace(/\{([a-z0-9_]+)\}/g, (whole, name) => values[name] ?? whole);
}

let setting = { locale: 'system', fallback: 'en' };
let systemLanguages: () => readonly string[] = () => [];

export function useSystemLanguages(languages: () => readonly string[]): void {
  systemLanguages = languages;
}
export function useLanguage(locale: string, fallback: string): void {
  setting = { locale, fallback };
}
/** Looked up at each call, so a change of language applies to the next text. */
export function text(id: string, values?: Record<string, string>): string {
  return translate(CATALOGS, id, { ...setting, system: systemLanguages() }, values);
}
