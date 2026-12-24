// The extension's strings, taken from the catalogs in ../locales. Only the
// lines it needs are read, so no TOML parser is required; a needed line in a
// form this does not read stops the build.
import { readFileSync, readdirSync } from 'node:fs';
import { join } from 'node:path';

const needed = (id) => id.startsWith('gext.') || id === 'paste.manual';
const LANGUAGE_TAG = /^[A-Za-z]{2,3}(-[A-Za-z0-9]{2,8})*$/;
const ESCAPES = { '"': '"', '\\': '\\', b: '\b', t: '\t', n: '\n', f: '\f', r: '\r' };

/** The one-line string that `value` holds, or null when it is anything else.
 * A comment may follow it. */
function oneLineString(value) {
  const match = /^(?:"((?:[^"\\]|\\.)*)"|'([^']*)')[ \t]*(?:#.*)?$/.exec(value);
  if (!match) return null;
  if (match[1] === undefined) return match[2];
  let readable = true;
  const text = match[1].replace(/\\(u[0-9A-Fa-f]{4}|U[0-9A-Fa-f]{8}|.)/g, (_, escape) => {
    if (escape.length > 1) return String.fromCodePoint(parseInt(escape.slice(1), 16));
    if (!(escape in ESCAPES)) readable = false;
    return ESCAPES[escape] ?? '';
  });
  return readable ? text : null;
}

/** The multi-line string a line leaves open, so that its text is not read as
 * entries. */
function opened(line) {
  let quote = null;
  for (const token of line.match(/"""|'''|"(?:[^"\\]|\\.)*"|'[^']*'|#|./g) ?? []) {
    if (quote) { if (token === quote) quote = null; continue; }
    if (token === '#') break;
    if (token === '"""' || token === "'''") quote = token;
  }
  return quote;
}

function readCatalog(file, source) {
  const messages = {};
  let draft = false;
  let table = '';
  let open = null;
  source.replace(/^\uFEFF/, '').split(/\r?\n/).forEach((raw, index) => {
    const fail = (why) => { throw new Error(`${file}:${index + 1}: ${why}`); };
    let line = raw.trim();
    if (open) {
      const end = line.indexOf(open);
      if (end >= 0) open = opened(line.slice(end + 3));
      return;
    }
    if (line.startsWith('#') || line === '') return;
    // Other spellings of a table would hide `draft` or a message from here.
    if (line.startsWith('[')) {
      table = line.replace(/[ \t]*#.*$/, '');
      if (table !== '[catalog]' && table !== '[messages]') {
        fail('the only tables are [catalog] and [messages], written like this');
      }
      return;
    }
    if (table === '') fail('write keys under [catalog] or [messages]');
    const entry = /^(?:"([^"]*)"|'([^']*)'|([A-Za-z0-9_.-]+))[ \t]*=[ \t]*(.*)$/.exec(line);
    if (entry) {
      const [, basic, literal, bare, value] = entry;
      const key = basic ?? literal ?? bare;
      if (table === '[catalog]' && key === 'draft') {
        const flag = /^(true|false)[ \t]*(?:#.*)?$/.exec(value);
        if (!flag) fail('draft must be true or false');
        draft = flag[1] === 'true';
      } else if (table === '[messages]' && needed(key)) {
        // A bare dotted key is a table in TOML, not this id.
        if (bare !== undefined) fail('put the id in quotes');
        const text = oneLineString(value);
        if (text === null) fail('write the message as one "..." string on this line');
        messages[key] = text;
      }
    }
    open = opened(line);
  });
  return { draft, messages };
}

const placeholders = (text) => [...new Set(text.match(/\{[a-z0-9_]+\}/g) ?? [])].sort().join();

/** English and each translation in `folder`, by language tag. A draft is left
 * out unless `drafts`. */
export function buildCatalogs(folder, { drafts = false } = {}) {
  const read = (name) => readCatalog(name, readFileSync(join(folder, name), 'utf8'));
  const en = read('en.toml').messages;
  const catalogs = { en };
  for (const name of readdirSync(folder).sort()) {
    const tag = name.replace(/\.toml$/, '');
    if (tag === name || tag.toLowerCase() === 'en' || !LANGUAGE_TAG.test(tag)) continue;
    const { draft, messages } = read(name);
    if (draft && !drafts) continue;
    // As the program does: an unusable string is left to the fallback.
    catalogs[tag] = Object.fromEntries(Object.entries(messages).filter(([id, text]) =>
      text.trim() !== '' && id in en && placeholders(text) === placeholders(en[id])));
  }
  return catalogs;
}

export function catalogModule(catalogs) {
  return '// Generated from locales/ by scripts/build.mjs.\n'
    + `export const CATALOGS = ${JSON.stringify(catalogs, null, 2)};\n`;
}
